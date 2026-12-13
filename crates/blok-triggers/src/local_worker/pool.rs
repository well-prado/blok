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
use super::protocol::{
    CallReply, Takes, WorkerCtx, WorkerRequest, WorkerResponse, answer_call, encode_line, outcome,
    parse_frame, probe, read_frame,
};

const MAX_POOL_SIZE: usize = 64;
/// Requests a concurrent worker takes at once.
const CONCURRENT_CAPACITY: usize = 64;
/// How long a worker may take to answer a request that was cancelled before it is killed as stuck.
const ABANDON_GRACE: Duration = Duration::from_secs(2);
const EXITED: &str = "persistent worker exited before returning a response";

/// Frames for one request; `None` once the request was cancelled and its answer is unwanted.
type Route = Option<mpsc::UnboundedSender<Result<WorkerResponse, String>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One worker process. Its writer task owns stdin and writes whole lines; its reader task owns
/// stdout and hands each frame to the request it belongs to.
struct Worker {
    lines: mpsc::UnboundedSender<Vec<u8>>,
    routes: Mutex<HashMap<u64, Route>>,
    in_flight: AtomicUsize,
    /// Requests the worker is running, that is not waiting on the host's answer to a call.
    running: AtomicUsize,
    /// Responses read so far: a worker that gives none in `ABANDON_GRACE` is stuck.
    answered: AtomicU64,
    capacity: usize,
    takes: Takes,
    alive: AtomicBool,
    next_id: AtomicU64,
    child: Mutex<Child>,
}

impl Worker {
    fn load(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Takes one unit of this worker's capacity, if it is alive and has one free. A worker whose
    /// requests hold their threads takes one only while each of its own waits on a call.
    fn reserve(&self) -> bool {
        if !self.alive.load(Ordering::Acquire) {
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

    fn send(&self, value: &impl Serialize) -> Result<(), String> {
        let line = encode_line(value)?;
        self.lines.send(line).map_err(|_| EXITED.to_owned())
    }

    fn kill(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = lock(&self.child).start_kill();
    }

    /// Hands a frame to its request. A frame without an id belongs to the one request a
    /// one-at-a-time worker holds. A call from a cancelled request is refused, so it can finish.
    fn deliver(&self, frame: WorkerResponse, freed: &Notify) {
        let mut routes = lock(&self.routes);
        let only = if routes.len() == 1 {
            routes.keys().next().copied()
        } else {
            None
        };
        let Some(id) = frame.id.or(only) else {
            return;
        };
        if frame.call.is_some() {
            self.called(freed);
            let refused = match routes.get(&id) {
                Some(Some(tx)) => tx.send(Ok(frame)).is_err(),
                _ => true,
            };
            drop(routes);
            if refused {
                let reply = CallReply::refused(id, "cancelled", "the request was cancelled".into());
                let _ = self.answer(&reply);
            }
            return;
        }
        let Some(route) = routes.remove(&id) else {
            return;
        };
        drop(routes);
        self.running.fetch_sub(1, Ordering::AcqRel);
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.answered.fetch_add(1, Ordering::AcqRel);
        freed.notify_one();
        if let Some(tx) = route {
            let _ = tx.send(Ok(frame));
        }
    }

    /// The process is gone or broke the protocol: every request still on it fails with `why`.
    fn retire(&self, why: &str) {
        self.kill();
        for (_, route) in lock(&self.routes).drain() {
            if let Some(tx) = route {
                let _ = tx.send(Err(why.to_owned()));
            }
        }
    }
}

/// Starts a worker process, probes it and starts its writer and reader tasks.
async fn boot(launch: &WorkerLaunch, freed: &Arc<Notify>) -> Result<Arc<Worker>, BlokError> {
    let node_id = launch.runtime_id.as_str();
    let mut child = launch.command().spawn().map_err(|e| {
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
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(BlokError::unexpected("worker stdio unavailable", node_id));
    };
    let mut stdout = BufReader::new(stdout);
    let takes = probe(&mut stdin, &mut stdout, node_id).await?;
    let (lines, queued) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker {
        lines,
        routes: Mutex::new(HashMap::new()),
        in_flight: AtomicUsize::new(0),
        running: AtomicUsize::new(0),
        answered: AtomicU64::new(0),
        capacity: if takes == Takes::One {
            1
        } else {
            CONCURRENT_CAPACITY
        },
        takes,
        alive: AtomicBool::new(true),
        next_id: AtomicU64::new(1),
        child: Mutex::new(child),
    });
    tokio::spawn(write_lines(stdin, queued));
    tokio::spawn(read_frames(
        stdout,
        Arc::downgrade(&worker),
        Arc::clone(freed),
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
async fn read_frames(mut stdout: BufReader<ChildStdout>, worker: Weak<Worker>, freed: Arc<Notify>) {
    let why = loop {
        let frame = match read_frame(&mut stdout).await {
            Ok((line, start)) => parse_frame(&line[start..]),
            Err(why) => break why,
        };
        let Some(worker) = worker.upgrade() else {
            return;
        };
        match frame {
            Ok(frame) => worker.deliver(frame, &freed),
            Err(why) => break why,
        }
    };
    if let Some(worker) = worker.upgrade() {
        worker.retire(&why);
    }
    freed.notify_waiters();
}

/// A request on a worker: if it is dropped before the worker answered (a client gone, a timeout),
/// the answer is discarded and a call it was answering is refused. A worker that `ABANDON_GRACE`
/// later has neither given that answer nor any other is stuck, and is killed.
struct InFlight {
    worker: Arc<Worker>,
    id: u64,
    /// The host is running one of this request's calls: the worker waits for its reply.
    answering: AtomicBool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let abandoned = match lock(&self.worker.routes).get_mut(&self.id) {
            Some(route) => route.take().is_some(),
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
        let (worker, id) = (Arc::clone(&self.worker), self.id);
        let answered = worker.answered.load(Ordering::Acquire);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            worker.kill();
            return;
        };
        runtime.spawn(async move {
            tokio::time::sleep(ABANDON_GRACE).await;
            let silent = worker.answered.load(Ordering::Acquire) == answered;
            if silent && lock(&worker.routes).contains_key(&id) {
                worker.kill();
            }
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
            ctx: WorkerCtx {
                connections: &ctx.connections,
                node_id: &ctx.contract.id,
                run_id: ctx.run_id.as_deref(),
            },
            id,
            input,
            module,
        };
        let (tx, frames) = mpsc::unbounded_channel();
        lock(&worker.routes).insert(id, Some(tx));
        let in_flight = InFlight {
            worker,
            id,
            answering: AtomicBool::new(false),
        };
        if let Err(why) = in_flight.worker.send(&request) {
            in_flight.worker.retire(&why);
            return Err(BlokError::unexpected(why, node_id));
        }
        serve(&in_flight, frames, ctx)
            .await
            .map_err(|why| BlokError::unexpected(why, node_id))?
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
    let Some(first) = workers.first() else {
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
    if workers.len() + booting < cap {
        shared.booting.fetch_add(1, Ordering::AcqRel);
        tokio::spawn(boot_into(Arc::clone(shared)));
    }
    let roomiest = workers.iter().min_by_key(|w| w.load());
    match roomiest {
        Some(worker) if worker.reserve() => Pick::Got(Arc::clone(worker)),
        _ => Pick::Wait,
    }
}

/// Boots a worker into the pool. The caller has counted it in `booting`.
async fn boot_into(shared: Arc<Shared>) -> Result<Arc<Worker>, BlokError> {
    let booted = boot(&shared.launch, &shared.freed).await;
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
    mut frames: mpsc::UnboundedReceiver<Result<WorkerResponse, String>>,
    ctx: &NodeContext,
) -> Result<Result<Value, BlokError>, String> {
    loop {
        let frame = match frames.recv().await {
            Some(frame) => frame?,
            None => return Err(EXITED.to_owned()),
        };
        if frame.call.is_none() {
            return Ok(outcome(frame, ctx));
        }
        in_flight.answering.store(true, Ordering::Release);
        let reply = answer_call(&frame, ctx, in_flight.id).await;
        in_flight.worker.answer(&reply)?;
        in_flight.answering.store(false, Ordering::Release);
    }
}
