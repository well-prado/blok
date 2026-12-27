//! The persistent worker pool of one runtime (ADR 0019): each worker process takes one request at
//! a time, or many when it says it can (ADR 0025).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::NodeContext;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Notify, mpsc};

use super::WorkerLaunch;
use super::output::forward_user_output;
use super::protocol::{
    CallReply, MAX_LINE_BYTES, Oversized, Read, Takes, WorkerCtx, WorkerRequest, WorkerResponse,
    answer_call, encode_line, outcome, parse_frame, ping_request, probe, read_frame,
};
use super::telling::{Teller, is_telling, tell_late};

const MAX_POOL_SIZE: usize = 64;
/// Requests a concurrent worker takes at once.
const CONCURRENT_CAPACITY: usize = 64;
/// How long a worker may take to answer a request that was cancelled before it is killed as stuck
/// (or, when it still answers a ping, retired once nothing it runs is wanted).
const ABANDON_GRACE: Duration = Duration::from_secs(2);
/// How long a new worker may take to answer its probe (a JVM or a VM included).
const BOOT_TIMEOUT: Duration = Duration::from_mins(1);
const EXITED: &str = "persistent worker exited before returning a response";

pub use blok_domain::error::{CODE_INPUT_TOO_LARGE, CODE_OUTPUT_TOO_LARGE, CODE_WORKER_LOST};

fn worker_lost(why: String, node_id: &str) -> BlokError {
    BlokError::new(CODE_WORKER_LOST, why, node_id, ErrorCategory::Dependency)
        .with_http_status(503)
        .with_remediation(
            "A fresh worker serves the next attempt, and a durable run retries by itself. A step \
             with an outside effect passes ctx.stepKey as its idempotency key, so a retry never repeats it.",
        )
}

/// A line over the protocol's limit (ADR 0019): not retryable, the same step writes it again.
fn too_large(code: &str, line: &str, bytes: u64, node_id: &str) -> BlokError {
    let message = format!(
        "{node_id}: its {line} is {bytes} bytes of JSON, over the {MAX_LINE_BYTES} byte (16 MiB) line limit of the worker protocol."
    );
    BlokError::new(code, message, node_id, ErrorCategory::Internal)
        .with_retryable(false)
        .with_details(serde_json::json!({ "bytes": bytes, "limitBytes": MAX_LINE_BYTES }))
        .with_remediation(
            "Keep large data out of a step's input and output: write it to storage (@blok/storage, \
             a table through ctx.sql) and pass a reference (a key, an id, a signed URL) instead.",
        )
}

/// Why a request ends without a response frame it can use.
#[derive(Debug)]
enum Unanswered {
    /// The worker died or broke the protocol: `worker_lost`.
    Lost(String),
    /// Its frame was over the line limit and skipped: `output_too_large`.
    TooLarge(u64),
}

impl Unanswered {
    fn into_error(self, node_id: &str) -> BlokError {
        match self {
            Self::Lost(why) => worker_lost(why, node_id),
            Self::TooLarge(bytes) => too_large(CODE_OUTPUT_TOO_LARGE, "output", bytes, node_id),
        }
    }
}

/// A request the worker runs: who waits for its frames, and where what it says goes.
struct Routed {
    to: Route,
    /// None for a ping.
    teller: Option<Arc<Teller>>,
}

/// Frames for one request; `None` once the request was cancelled and its answer is unwanted.
type Route = Option<mpsc::UnboundedSender<Result<WorkerResponse, Unanswered>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One worker process. Its writer task owns stdin and writes whole lines; its reader task owns
/// stdout and hands each frame to the request it belongs to.
struct Worker {
    lines: mpsc::UnboundedSender<Vec<u8>>,
    routes: Mutex<HashMap<u64, Routed>>,
    in_flight: AtomicUsize,
    /// Requests the worker is running, that is not waiting on the host's answer to a call.
    running: AtomicUsize,
    /// Requests it still runs whose answer nobody wants (a step timeout, a client gone): until
    /// they answer, the worker takes no new request (BLOK-183).
    abandoned: AtomicUsize,
    /// It may be stuck on an abandoned request: it is killed once nothing it runs is wanted.
    retiring: AtomicBool,
    capacity: usize,
    takes: Takes,
    alive: AtomicBool,
    /// The host killed it: a request it ran was abandoned and never answered.
    stuck: AtomicBool,
    next_id: AtomicU64,
    runtime_id: String,
    pid: Option<u32>,
    child: Mutex<Child>,
}

impl Worker {
    fn load(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Alive and not holding an abandoned request: it may take a new one.
    fn usable(&self) -> bool {
        self.alive.load(Ordering::Acquire)
            && self.abandoned.load(Ordering::Acquire) == 0
            && !self.retiring.load(Ordering::Acquire)
    }

    /// Takes one unit of this worker's capacity, if it is alive and has one free. A worker whose
    /// requests hold their threads takes one only while each of its own waits on a call.
    fn reserve(&self) -> bool {
        if !self.usable() {
            return false;
        }
        let gated = self.takes == Takes::AtCalls;
        if gated {
            let idle = self
                .running
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
            if idle.is_err() {
                return false;
            }
        } else {
            self.running.fetch_add(1, Ordering::AcqRel);
        }
        let mut n = self.in_flight.load(Ordering::Acquire);
        while n < self.capacity {
            match self.in_flight.compare_exchange_weak(
                n,
                n + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(now) => n = now,
            }
        }
        self.running.fetch_sub(1, Ordering::AcqRel);
        false
    }

    /// One of this worker's requests now waits on the host's answer to a call.
    fn called(&self, freed: &Notify) {
        self.running.fetch_sub(1, Ordering::AcqRel);
        if self.takes == Takes::AtCalls {
            freed.notify_one();
        }
    }

    /// Sends the host's answer to a call: its request runs again from here.
    fn answer(&self, reply: &CallReply) -> Result<(), String> {
        self.running.fetch_add(1, Ordering::AcqRel);
        self.send(reply)
    }

    /// Queues a line. Fails once the worker is dead: a request routed after `retire` drained the
    /// routes would wait forever (`kill` marks it dead before the drain).
    fn send(&self, value: &impl Serialize) -> Result<(), String> {
        self.queue(encode_line(value)?)
    }

    fn queue(&self, line: Vec<u8>) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(EXITED.to_owned());
        }
        self.lines.send(line).map_err(|_| EXITED.to_owned())
    }

    /// Request `id` need not go on (BLOK-463): its run was asked to stop, or nobody waits for it.
    /// Only a worker that reads while its handlers run hears it; in the others a handler asks
    /// (the `stopped` call).
    fn tell_stop(&self, id: u64) {
        if self.takes == Takes::Many {
            let _ = self.send(&serde_json::json!({ "id": id, "stop": true }));
        }
    }

    /// Gives back the capacity `reserve` took, for a request that was never sent.
    fn release(&self, freed: &Notify) {
        self.running.fetch_sub(1, Ordering::AcqRel);
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        freed.notify_one();
    }

    fn kill(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = lock(&self.child).start_kill();
    }

    /// `why` the process is gone, with its pid and how it ended (an exit code, a signal), which
    /// the process gives once reaped: a few milliseconds after its stdout closes.
    async fn obituary(&self, why: String) -> String {
        let mut status = None;
        for _ in 0..50 {
            status = lock(&self.child).try_wait().ok().flatten();
            if status.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let why = if self.stuck.load(Ordering::Acquire) {
            format!(
                "the host killed the worker: a request it ran was abandoned (a step timeout, a client gone) and no answer came within {} s",
                ABANDON_GRACE.as_secs()
            )
        } else {
            why
        };
        let pid = self
            .pid
            .map_or_else(|| "?".to_owned(), |pid| pid.to_string());
        match status {
            Some(status) => format!("{why} (worker pid {pid}, {status})"),
            None => format!("{why} (worker pid {pid})"),
        }
    }

    /// Hands a frame to its request. A frame without an id belongs to the one request a
    /// one-at-a-time worker holds. A call from a cancelled request is refused, so it can finish.
    fn deliver(&self, frame: WorkerResponse, freed: &Notify) {
        let routes = lock(&self.routes);
        let only = if routes.len() == 1 {
            routes.keys().next().copied()
        } else {
            None
        };
        let id = frame.id.or(only);
        if frame.call.as_deref().is_some_and(is_telling) {
            let teller = id
                .and_then(|id| routes.get(&id))
                .and_then(|request| request.teller.clone());
            drop(routes);
            match teller {
                Some(teller) => teller.tell(frame),
                None => tell_late(frame, &self.runtime_id),
            }
            return;
        }
        let Some(id) = id else {
            return;
        };
        if frame.call.is_some() {
            self.called(freed);
            let refused = match routes.get(&id) {
                Some(Routed { to: Some(tx), .. }) => tx.send(Ok(frame)).is_err(),
                _ => true,
            };
            drop(routes);
            if refused {
                let reply = CallReply::refused(id, "cancelled", "the request was cancelled".into());
                let _ = self.answer(&reply);
            }
            return;
        }
        drop(routes);
        if let Some(tx) = self.finish(id, freed) {
            let _ = tx.send(Ok(frame));
        }
    }

    /// Request `id` got its last frame: its capacity is free. Returns where its answer goes.
    fn finish(&self, id: u64, freed: &Notify) -> Route {
        let mut routes = lock(&self.routes);
        let route = routes.remove(&id)?.to;
        let idle = routes.values().all(|routed| routed.to.is_none());
        drop(routes);
        self.running.fetch_sub(1, Ordering::AcqRel);
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        let back = route.is_none() && self.abandoned.fetch_sub(1, Ordering::AcqRel) == 1;
        if back {
            // Its abandoned requests all answered: back in rotation.
            self.retiring.store(false, Ordering::Release);
            freed.notify_waiters();
        } else if idle && self.retiring.load(Ordering::Acquire) {
            self.stuck.store(true, Ordering::Release);
            self.kill();
        }
        freed.notify_one();
        route
    }

    /// Sends a request for no module, which every worker answers at once with `invalid_handler`
    /// unless something blocks it: one whose event loop is stuck in a handler never does.
    fn ping(&self) -> Option<mpsc::UnboundedReceiver<Result<WorkerResponse, Unanswered>>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let routed = Routed {
            to: Some(tx),
            teller: None,
        };
        lock(&self.routes).insert(id, routed);
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        self.running.fetch_add(1, Ordering::AcqRel);
        let ping = ping_request(id);
        self.send(&ping).ok().map(|()| rx)
    }

    /// After `ABANDON_GRACE`, request `id` that nobody waits for is still running. A worker that
    /// takes many requests and still answered a ping is alive with that request stuck in it (a
    /// slow call, a goroutine looping): it takes no new request and is killed once the requests
    /// still wanted are done. Any other is stuck and is killed now.
    fn overdue(&self, pinged: Option<bool>) {
        if pinged == Some(true) {
            self.retiring.store(true, Ordering::Release);
            if lock(&self.routes)
                .values()
                .any(|routed| routed.to.is_some())
            {
                return;
            }
        }
        self.stuck.store(true, Ordering::Release);
        self.kill();
    }

    /// A frame over the line limit, skipped on stdout: its request fails with `output_too_large`
    /// and the worker keeps serving. A call is refused with that code, so its handler ends. False
    /// when the frame names no request and more than one is in flight: the worker is retired.
    fn oversized(&self, big: &Oversized, freed: &Notify) -> bool {
        if big.telling {
            let note = format!("a log line of {} bytes was not kept", big.bytes);
            forward_user_output(note.as_bytes(), &self.runtime_id);
            return true;
        }
        let mut routes = lock(&self.routes);
        let only = if routes.len() == 1 {
            routes.keys().next().copied()
        } else {
            None
        };
        let Some(id) = big.id.or(only) else {
            return routes.is_empty();
        };
        let route = if big.call {
            self.called(freed);
            let route = routes.get_mut(&id).and_then(|routed| routed.to.take());
            drop(routes);
            if route.is_some() {
                // Its handler still runs until it sees the refusal: nobody waits for it now.
                self.abandoned.fetch_add(1, Ordering::AcqRel);
            }
            route
        } else {
            drop(routes);
            self.finish(id, freed)
        };
        if let Some(tx) = route {
            let _ = tx.send(Err(Unanswered::TooLarge(big.bytes)));
        }
        if big.call {
            let message = format!(
                "The ctx.sql call is {} bytes, over the {MAX_LINE_BYTES} byte line limit.",
                big.bytes
            );
            let _ = self.answer(&CallReply::refused(id, CODE_OUTPUT_TOO_LARGE, message));
        }
        true
    }

    /// The process is gone or broke the protocol: every request still on it fails with `why`.
    /// Returns how many there were.
    fn retire(&self, why: &str) -> usize {
        self.kill();
        let mut routes = lock(&self.routes);
        let lost = routes.len();
        for (_, routed) in routes.drain() {
            if let Some(tx) = routed.to {
                let _ = tx.send(Err(Unanswered::Lost(why.to_owned())));
            }
        }
        lost
    }
}

/// Starts a worker process, probes it and starts its writer and reader tasks.
async fn boot(shared: &Arc<Shared>) -> Result<Arc<Worker>, BlokError> {
    let launch = &shared.launch;
    let node_id = launch.runtime_id.as_str();
    let mut child = super::launcher::spawn(launch.command()).await.map_err(|e| {
        BlokError::new(
            "missing_host_runtime",
            format!(
                "Failed to start persistent {} worker ({}): {e}. Ensure `{}` is installed and on PATH.",
                launch.runtime_id, launch.program, launch.program
            ),
            node_id,
            ErrorCategory::Configuration,
        )
    })?;
    super::output::forward_stderr(&mut child, node_id);
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(BlokError::unexpected("worker stdio unavailable", node_id));
    };
    let mut stdout = BufReader::new(stdout);
    let probed = tokio::time::timeout(BOOT_TIMEOUT, probe(&mut stdin, &mut stdout, node_id));
    let takes = probed.await.map_err(|_| {
        let message = format!(
            "the {} worker did not answer its probe within {} s",
            launch.runtime_id,
            BOOT_TIMEOUT.as_secs()
        );
        BlokError::unexpected(message, node_id)
    })??;
    let (lines, queued) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker {
        lines,
        routes: Mutex::new(HashMap::new()),
        in_flight: AtomicUsize::new(0),
        running: AtomicUsize::new(0),
        abandoned: AtomicUsize::new(0),
        retiring: AtomicBool::new(false),
        capacity: if takes == Takes::One {
            1
        } else {
            CONCURRENT_CAPACITY
        },
        takes,
        alive: AtomicBool::new(true),
        stuck: AtomicBool::new(false),
        next_id: AtomicU64::new(1),
        runtime_id: node_id.to_owned(),
        pid: child.id(),
        child: Mutex::new(child),
    });
    tokio::spawn(write_lines(stdin, queued));
    tokio::spawn(read_frames(
        stdout,
        Arc::downgrade(&worker),
        Arc::downgrade(shared),
    ));
    Ok(worker)
}

async fn write_lines(mut stdin: ChildStdin, mut queued: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(line) = queued.recv().await {
        if stdin.write_all(&line).await.is_err() {
            break;
        }
    }
}

/// Reads frames until the process ends or breaks the protocol, then fails what is left on it.
/// A worker that dies under requests while its pool serves is replaced at once.
async fn read_frames(mut stdout: BufReader<ChildStdout>, worker: Weak<Worker>, pool: Weak<Shared>) {
    let Some(freed) = pool.upgrade().map(|shared| Arc::clone(&shared.freed)) else {
        return;
    };
    let why = loop {
        let read = read_frame(&mut stdout).await;
        let Some(worker) = worker.upgrade() else {
            return;
        };
        let frame = match read {
            Ok(Read::Frame(line, start)) => parse_frame(&line[start..]),
            Ok(Read::Oversized(big)) if worker.oversized(&big, &freed) => continue,
            Ok(Read::Oversized(big)) => {
                break format!(
                    "the worker wrote a frame of {} bytes, over the {MAX_LINE_BYTES} byte line limit, that names none of its requests",
                    big.bytes
                );
            }
            Err(why) => break why,
        };
        match frame {
            Ok(frame) => worker.deliver(frame, &freed),
            Err(why) => break why,
        }
    };
    let Some(worker) = worker.upgrade() else {
        return;
    };
    worker.kill();
    let lost = worker.retire(&worker.obituary(why).await);
    freed.notify_waiters();
    if let (true, Some(shared)) = (lost > 0, pool.upgrade()) {
        replace(&shared);
    }
}

/// Starts a fresh worker unless one is alive or starting, so the retry of what died does not wait
/// for a boot. Only a worker that died under requests gets here: one that cannot stay up never
/// loops, the next request starts it.
fn replace(shared: &Arc<Shared>) {
    let workers = lock(&shared.workers);
    let alive = workers.iter().any(|w| w.alive.load(Ordering::Acquire));
    if alive || shared.booting.load(Ordering::Acquire) > 0 {
        return;
    }
    shared.booting.fetch_add(1, Ordering::AcqRel);
    drop(workers);
    tokio::spawn(boot_into(Arc::clone(shared)));
}

/// A request on a worker: if it is dropped before the worker answered (a client gone, a timeout),
/// the answer is discarded and a call it was answering is refused. The worker takes no new request
/// until that answer comes; one that `ABANDON_GRACE` later has not given it is stuck, and is killed
/// (see [`Worker::overdue`]).
struct InFlight {
    worker: Arc<Worker>,
    id: u64,
    /// The host is running one of this request's calls: the worker waits for its reply.
    answering: AtomicBool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let abandoned = match lock(&self.worker.routes).get_mut(&self.id) {
            Some(routed) => {
                let abandoned = routed.to.take().is_some();
                if abandoned {
                    self.worker.abandoned.fetch_add(1, Ordering::AcqRel);
                }
                abandoned
            }
            None => false,
        };
        if !abandoned {
            return;
        }
        if self.answering.load(Ordering::Acquire) {
            let reply =
                CallReply::refused(self.id, "cancelled", "the request was cancelled".into());
            let _ = self.worker.answer(&reply);
        }
        self.worker.tell_stop(self.id);
        let (worker, id) = (Arc::clone(&self.worker), self.id);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            worker.kill();
            return;
        };
        runtime.spawn(async move {
            // A worker whose requests hold their thread would queue the ping behind the stuck one.
            let mut ping = (worker.takes == Takes::Many)
                .then(|| worker.ping())
                .flatten();
            tokio::time::sleep(ABANDON_GRACE).await;
            if !lock(&worker.routes).contains_key(&id) {
                return;
            }
            let pinged = ping.as_mut().map(|rx| matches!(rx.try_recv(), Ok(Ok(_))));
            worker.overdue(pinged);
        });
    }
}

enum Pick {
    Got(Arc<Worker>),
    Boot,
    Wait,
}

struct Shared {
    launch: Arc<WorkerLaunch>,
    workers: Mutex<Vec<Arc<Worker>>>,
    booting: AtomicUsize,
    /// Signaled when a request's answer frees capacity, a worker starts, or one fails to start.
    freed: Arc<Notify>,
    /// Processes for workers whose requests hold them (one at a time, or at calls), and for event
    /// loops (one per CPU).
    max_workers: usize,
    max_concurrent_workers: usize,
}

/// Persistent worker pool for one runtime kind: reuses running processes, starts more under
/// concurrent load up to its size, and replaces a process that dies or breaks the protocol.
pub struct PersistentLocalWorker {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PersistentLocalWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentLocalWorker")
            .field("runtime", &self.shared.launch.runtime_id)
            .field("pool_size", &self.shared.max_workers)
            .finish_non_exhaustive()
    }
}

fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

fn default_pool_size() -> usize {
    if let Ok(raw) = std::env::var("BLOK_WORKER_POOL_SIZE")
        && let Ok(parsed) = raw.trim().parse::<usize>()
    {
        return parsed.clamp(1, MAX_POOL_SIZE);
    }
    pool_size_for(cpus())
}

/// Eight per CPU (8 to 32) for workers whose requests hold them: a one-at-a-time worker holds its
/// process while it waits on the host for `ctx.sql`, and on one CPU two of them queued a
/// database-bound load until it fell behind; a handler that blocks holds its worker just the same.
pub(super) fn pool_size_for(cpus: usize) -> usize {
    (cpus * 8).clamp(8, 32)
}

impl PersistentLocalWorker {
    pub(super) fn launch(&self) -> &Arc<WorkerLaunch> {
        &self.shared.launch
    }

    pub fn new(launch: Arc<WorkerLaunch>) -> Self {
        let size = launch.max_processes.unwrap_or_else(default_pool_size);
        Self::with_pool_size(launch, size)
    }

    pub fn with_pool_size(launch: Arc<WorkerLaunch>, pool_size: usize) -> Self {
        let max_workers = pool_size.clamp(1, MAX_POOL_SIZE);
        Self {
            shared: Arc::new(Shared {
                launch,
                workers: Mutex::new(Vec::new()),
                booting: AtomicUsize::new(0),
                freed: Arc::new(Notify::new()),
                max_workers,
                max_concurrent_workers: cpus().min(max_workers),
            }),
        }
    }

    /// Runs `module_path` on a worker of the pool. Cancel-safe: the request line is queued whole,
    /// and a request dropped mid-flight leaves its worker running for the requests after it.
    pub async fn execute(
        &self,
        node_id: &str,
        module_path: &Path,
        input: &Value,
        ctx: &NodeContext,
    ) -> Result<Value, BlokError> {
        let module = module_path.to_str().ok_or_else(|| {
            BlokError::invalid_input("Non-UTF8 module path for local node handler", node_id)
        })?;
        let worker = self.acquire().await?;
        let id = worker.next_id.fetch_add(1, Ordering::Relaxed);
        let request = WorkerRequest {
            ctx: WorkerCtx::of(ctx),
            id,
            input,
            module,
        };
        let line = match encode_line(&request) {
            Ok(line) if line.len() <= MAX_LINE_BYTES => line,
            refused => {
                worker.release(&self.shared.freed);
                return Err(match refused {
                    Ok(line) => {
                        too_large(CODE_INPUT_TOO_LARGE, "input", line.len() as u64, node_id)
                    }
                    Err(why) => BlokError::unexpected(why, node_id),
                });
            }
        };
        let (tx, frames) = mpsc::unbounded_channel();
        let routed = Routed {
            to: Some(tx),
            teller: Some(Arc::new(Teller::of(ctx, &worker.runtime_id))),
        };
        lock(&worker.routes).insert(id, routed);
        let in_flight = InFlight {
            worker,
            id,
            answering: AtomicBool::new(false),
        };
        if let Err(why) = in_flight.worker.queue(line) {
            in_flight.worker.retire(&why);
            return Err(worker_lost(why, node_id));
        }
        serve(&in_flight, frames, ctx)
            .await
            .map_err(|why| why.into_error(node_id))?
    }

    /// Starts the first worker ahead of traffic and waits for it to answer its probe.
    pub async fn prewarm(&self) -> Result<(), BlokError> {
        let running = lock(&self.shared.workers)
            .iter()
            .any(|w| w.alive.load(Ordering::Acquire));
        if running {
            return Ok(());
        }
        self.shared.booting.fetch_add(1, Ordering::AcqRel);
        start(&self.shared).await.map(|_| ())
    }

    /// The pids of the workers that answered their probe and are alive.
    #[cfg(test)]
    pub(super) fn ready_pids(&self) -> Vec<u32> {
        lock(&self.shared.workers)
            .iter()
            .filter(|w| w.alive.load(Ordering::Acquire))
            .filter_map(|w| w.pid)
            .collect()
    }

    /// How many requests the alive workers were sent and have not answered.
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        lock(&self.shared.workers)
            .iter()
            .filter(|w| w.alive.load(Ordering::Acquire))
            .map(|w| lock(&w.routes).len())
            .sum()
    }

    /// A worker with a unit of capacity reserved for this request.
    async fn acquire(&self) -> Result<Arc<Worker>, BlokError> {
        loop {
            let freed = self.shared.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            match pick(&self.shared) {
                Pick::Got(worker) => return Ok(worker),
                Pick::Boot => {
                    start(&self.shared).await?;
                }
                Pick::Wait => freed.await,
            }
        }
    }
}

/// An idle worker first; else one more process when the pool can grow (the request takes it or a
/// worker freeing up, whichever comes first); else a concurrent worker with room; else wait.
fn pick(shared: &Arc<Shared>) -> Pick {
    let mut workers = lock(&shared.workers);
    workers.retain(|w| w.alive.load(Ordering::Acquire));
    if let Some(idle) = workers.iter().find(|w| w.load() == 0 && w.reserve()) {
        return Pick::Got(Arc::clone(idle));
    }
    let booting = shared.booting.load(Ordering::Acquire);
    // A worker holding an abandoned request may be stuck: it neither counts nor takes more.
    let usable: Vec<&Arc<Worker>> = workers.iter().filter(|w| w.usable()).collect();
    let Some(first) = usable.first() else {
        if booting > 0 {
            return Pick::Wait;
        }
        shared.booting.fetch_add(1, Ordering::AcqRel);
        return Pick::Boot;
    };
    let cap = if first.takes == Takes::Many {
        shared.max_concurrent_workers
    } else {
        shared.max_workers
    };
    if usable.len() + booting < cap {
        shared.booting.fetch_add(1, Ordering::AcqRel);
        tokio::spawn(boot_into(Arc::clone(shared)));
    }
    let roomiest = usable.iter().min_by_key(|w| w.load());
    match roomiest {
        Some(worker) if worker.reserve() => Pick::Got(Arc::clone(worker)),
        _ => Pick::Wait,
    }
}

/// Boots a worker into the pool. The caller has counted it in `booting`.
async fn boot_into(shared: Arc<Shared>) -> Result<Arc<Worker>, BlokError> {
    let booted = boot(&shared).await;
    if let Ok(worker) = &booted {
        lock(&shared.workers).push(Arc::clone(worker));
    }
    shared.booting.fetch_sub(1, Ordering::AcqRel);
    shared.freed.notify_waiters();
    booted
}

/// Boots a worker in its own task, so a request cancelled meanwhile never strands `booting`.
async fn start(shared: &Arc<Shared>) -> Result<Arc<Worker>, BlokError> {
    tokio::spawn(boot_into(Arc::clone(shared)))
        .await
        .map_err(|e| {
            let node_id = shared.launch.runtime_id.as_str();
            BlokError::unexpected(format!("worker start failed: {e}"), node_id)
        })?
}

/// Answers the request's calls until its response comes in.
async fn serve(
    in_flight: &InFlight,
    mut frames: mpsc::UnboundedReceiver<Result<WorkerResponse, Unanswered>>,
    ctx: &NodeContext,
) -> Result<Result<Value, BlokError>, Unanswered> {
    let exited = || Unanswered::Lost(EXITED.to_owned());
    let mut told = false;
    loop {
        let received = tokio::select! {
            biased;
            frame = frames.recv() => frame,
            () = asked_to_stop(ctx), if !told => {
                told = true;
                in_flight.worker.tell_stop(in_flight.id);
                continue;
            }
        };
        let Some(frame) = received else {
            return Err(exited());
        };
        let frame = frame?;
        if frame.call.is_none() {
            return Ok(outcome(frame, ctx));
        }
        in_flight.answering.store(true, Ordering::Release);
        let reply = tokio::select! {
            reply = answer_call(&frame, ctx, in_flight.id) => reply,
            // The worker died meanwhile: fail now, not when a slow query ends.
            gone = frames.recv() => return Err(match gone {
                Some(Err(why)) => why,
                Some(Ok(_)) => Unanswered::Lost("persistent worker answered while the host ran its call".to_owned()),
                None => exited(),
            }),
        };
        in_flight.worker.answer(&reply).map_err(Unanswered::Lost)?;
        in_flight.answering.store(false, Ordering::Release);
    }
}

/// Ends once the run of `ctx` was asked to stop; never for a call no run can stop.
async fn asked_to_stop(ctx: &NodeContext) {
    match &ctx.stop {
        Some(flag) => flag.raised().await,
        None => std::future::pending().await,
    }
}
