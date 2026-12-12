//! Persistent local multi-runtime worker pool over NDJSON stdio.
//!
//! Enforces the zero process-per-step rule: long-lived worker processes are spawned lazily per
//! runtime and reused across all invocations. Every language speaks the same protocol:
//!
//! - request line (stdin): `{"module": "<abs handler path>", "input": {..}, "ctx": {runId, nodeId, connections}}`
//! - response frame (stdout): `\x1e` + `{"ok": true, "output": ..}` or `{"ok": false, "code", "message"}` + `\n`
//!
//! The leading ASCII record separator (`\x1e`) marks protocol frames; any other stdout bytes are user
//! output and are forwarded to stderr, so a stray `print` can never corrupt the stream.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use blok_domain::{
    BlokError, DB_READ, ErrorCategory, NodeContract, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3,
};
use blok_engine::{NodeContext, NodeHandler, ResolvedConnections, SqlResult, SqlStatement};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::syntax_check::check_handler_syntax;

const MAX_RESPONSE_LINE_BYTES: u64 = 16 * 1024 * 1024;
/// ASCII record separator that opens every protocol frame on a worker's stdout.
const FRAME_MARKER: u8 = 0x1e;

const JS_WORKER_SCRIPT: &str = r#"
import readline from "node:readline";
import { pathToFileURL } from "node:url";

const protoWrite = process.stdout.write.bind(process.stdout);
const frame = (obj) => protoWrite("\x1e" + JSON.stringify(obj) + "\n");
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => process.stderr.write(args.join(" ") + "\n");
console.info = console.log;
console.debug = console.log;
const cache = new Map();
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const lines = rl[Symbol.asyncIterator]();

// ctx.sql (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
let pending = Promise.resolve();
function sql(query, params) {
  const batch = Array.isArray(query);
  const statements = batch ? query : [{ sql: query, params: params ?? [] }];
  const call = pending.then(async () => {
    frame({ call: "sql", statements });
    const { value, done } = await lines.next();
    if (done) throw new Error("the Blok host closed the worker during ctx.sql");
    const reply = JSON.parse(value);
    if (!reply.ok) throw Object.assign(new Error(reply.message), { code: reply.code });
    return batch ? reply.results : reply.results[0];
  });
  pending = call.catch(() => {});
  return call;
}

for (;;) {
  const { value: line, done } = await lines.next();
  if (done) break;
  if (!line.trim()) continue;
  try {
    const req = JSON.parse(line);
    let mod = cache.get(req.module);
    if (!mod) {
      mod = await import(pathToFileURL(req.module).href);
      cache.set(req.module, mod);
    }
    const fn = mod.default ?? mod.execute;
    if (typeof fn !== "function") {
      frame({ ok: false, code: "invalid_handler", message: `Module ${req.module} must export a default or execute(input, ctx) function.` });
      continue;
    }
    const output = await fn(req.input, { ...req.ctx, sql });
    await pending;
    frame({ ok: true, output: output ?? {} });
  } catch (err) {
    await pending;
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    frame({ ok: false, code, message });
  }
}
"#;

const PYTHON_WORKER_SCRIPT: &str = r#"
import importlib.util, json, sys

proto_out = sys.stdout
sys.stdout = sys.stderr
cache = {}

def frame(obj):
    proto_out.write("\x1e" + json.dumps(obj) + "\n")
    proto_out.flush()

def load_mod(path):
    mod = cache.get(path)
    if mod is None:
        spec = importlib.util.spec_from_file_location(f"_blok_node_{len(cache)}", path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load Python module at {path}")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        cache[path] = mod
    return mod

class SqlError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code

# ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
def sql(query, params=None):
    batch = isinstance(query, list)
    statements = query if batch else [{"sql": query, "params": list(params or [])}]
    frame({"call": "sql", "statements": statements})
    reply_line = sys.stdin.readline()
    if not reply_line:
        raise RuntimeError("the Blok host closed the worker during ctx['sql']")
    reply = json.loads(reply_line)
    if not reply.get("ok"):
        raise SqlError(reply.get("code") or "sql_error", reply.get("message") or "")
    return reply["results"] if batch else reply["results"][0]

while True:
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        mod = load_mod(req["module"])
        fn = getattr(mod, "execute", None) or getattr(mod, "run", None)
        if not callable(fn):
            frame({"ok": False, "code": "invalid_handler", "message": f"Module {req['module']} must define execute(input, ctx)."})
            continue
        out = fn(req["input"], {**req["ctx"], "sql": sql})
        frame({"ok": True, "output": out if out is not None else {}})
    except Exception as exc:
        code = getattr(exc, "code", None)
        if not isinstance(code, str) or not code:
            code = "node_runtime_error"
        frame({"ok": False, "code": code, "message": str(exc)})
"#;

/// Local script runtime backed by a single persistent OS child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LocalWorkerKind {
    NodeJs,
    Bun,
    Python3,
}

impl LocalWorkerKind {
    pub const fn runtime_id(self) -> &'static str {
        match self {
            Self::NodeJs => RUNTIME_NODEJS,
            Self::Bun => RUNTIME_BUN,
            Self::Python3 => RUNTIME_PYTHON3,
        }
    }

    pub const fn binary(self) -> &'static str {
        match self {
            Self::NodeJs => "node",
            Self::Bun => "bun",
            Self::Python3 => "python3",
        }
    }

    /// The interpreter command line that boots this runtime's persistent worker.
    pub fn launch(self) -> WorkerLaunch {
        let args: &[&str] = match self {
            Self::NodeJs => &["--input-type=module", "-e", JS_WORKER_SCRIPT],
            Self::Bun => &["-e", JS_WORKER_SCRIPT],
            Self::Python3 => &["-u", "-c", PYTHON_WORKER_SCRIPT],
        };
        WorkerLaunch::new(
            self.runtime_id(),
            crate::probe::tool_binary(self.binary()),
            args.iter().copied(),
        )
    }
}

/// How to start one persistent worker process: an interpreter plus its bootstrap script, or a
/// worker binary built ahead of time (compiled languages). Every slot of a pool runs this command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunch {
    pub runtime_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

impl WorkerLaunch {
    pub fn new<I, S>(runtime_id: &str, program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            runtime_id: runtime_id.to_owned(),
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
        }
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        // Handlers reach the database through `ctx.sql`, never with the server's credential.
        cmd.env_remove("DATABASE_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        cmd
    }
}

/// One request line, written straight from the borrowed input. Fields are in key order, as the
/// `json!` maps that wrote these lines before had them.
#[derive(Debug, Serialize)]
struct WorkerRequest<'a> {
    ctx: WorkerCtx<'a>,
    input: &'a Value,
    module: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkerCtx<'a> {
    connections: &'a ResolvedConnections,
    node_id: &'a str,
    run_id: Option<&'a str>,
}

/// The host's answer to a worker's call.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum CallReply {
    Done {
        ok: bool,
        results: Vec<SqlResult>,
    },
    Refused {
        code: &'static str,
        message: String,
        ok: bool,
    },
}

/// A frame from a worker: its response, or a call (`"call": "sql"`) the host answers on stdin.
#[derive(Debug, Deserialize)]
struct WorkerResponse {
    #[serde(default)]
    ok: bool,
    output: Option<Value>,
    code: Option<String>,
    message: Option<String>,
    call: Option<String>,
    #[serde(default)]
    statements: Vec<SqlStatement>,
}

struct RunningWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for RunningWorker {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

type Slot = Arc<Mutex<Option<RunningWorker>>>;
type SlotGuard = OwnedMutexGuard<Option<RunningWorker>>;

/// Persistent lazy-scaled worker pool for one runtime kind (reuses idle processes,
/// spawns up to `pool_size` workers on concurrent bursts, auto-restarts on transport failure).
pub struct PersistentLocalWorker {
    launch: Arc<WorkerLaunch>,
    slots: Vec<Slot>,
    /// Whether each slot currently holds a running worker (busy or idle).
    live: Vec<Arc<AtomicBool>>,
    next_slot: AtomicUsize,
}

impl std::fmt::Debug for PersistentLocalWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentLocalWorker")
            .field("runtime", &self.launch.runtime_id)
            .field("pool_size", &self.slots.len())
            .finish_non_exhaustive()
    }
}

const MAX_POOL_SIZE: usize = 64;

fn default_pool_size() -> usize {
    if let Ok(raw) = std::env::var("BLOK_WORKER_POOL_SIZE")
        && let Ok(parsed) = raw.trim().parse::<usize>()
    {
        return parsed.clamp(1, MAX_POOL_SIZE);
    }
    pool_size_for(std::thread::available_parallelism().map_or(1, std::num::NonZero::get))
}

/// Eight per CPU (8 to 32): a worker holds its slot while it waits on the host for `ctx.sql`,
/// and on one CPU two workers queued a database-bound load until it fell behind (ADR 0019).
fn pool_size_for(cpus: usize) -> usize {
    (cpus * 8).clamp(8, 32)
}

impl PersistentLocalWorker {
    pub fn new(launch: Arc<WorkerLaunch>) -> Self {
        Self::with_pool_size(launch, default_pool_size())
    }

    pub fn with_pool_size(launch: Arc<WorkerLaunch>, pool_size: usize) -> Self {
        let count = pool_size.clamp(1, MAX_POOL_SIZE);
        let slots = (0..count).map(|_| Arc::new(Mutex::new(None))).collect();
        let live = (0..count)
            .map(|_| Arc::new(AtomicBool::new(false)))
            .collect();
        Self {
            launch,
            slots,
            live,
            next_slot: AtomicUsize::new(0),
        }
    }

    /// Picks a slot: an idle running worker if there is one; otherwise, when the pool can grow,
    /// a new worker starts in the background and the request takes whichever comes first — that
    /// worker once it answers, or a busy one freeing up — so a burst never waits for an
    /// interpreter or VM boot it does not need. With no running worker at all, the caller spawns.
    async fn acquire_slot(&self) -> (usize, SlotGuard) {
        let mut first_empty = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            // Past the first empty slot only a running worker is worth a look: locking another
            // empty one, even for an instant, shows a concurrent request a full pool to queue on.
            if first_empty.is_some() && !self.live[idx].load(Ordering::Acquire) {
                continue;
            }
            if let Ok(guard) = Arc::clone(slot).try_lock_owned() {
                if guard.is_some() {
                    return (idx, guard);
                }
                if first_empty.is_none() {
                    first_empty = Some((idx, guard));
                }
            }
        }
        let busy = (0..self.slots.len()).find(|i| {
            self.live[*i].load(Ordering::Acquire)
                && first_empty.as_ref().is_none_or(|(e, _)| e != i)
        });
        match (first_empty, busy) {
            (Some((idx, guard)), Some(busy_idx)) => self.race_growth(idx, guard, busy_idx).await,
            (Some(empty), None) => empty,
            (None, _) => {
                // Every slot is busy or still booting: queue on a running worker when there is one,
                // never behind a worker that is still starting.
                let len = self.slots.len();
                let start = self.next_slot.fetch_add(1, Ordering::Relaxed);
                let idx = (0..len)
                    .map(|offset| (start + offset) % len)
                    .find(|i| self.live[*i].load(Ordering::Acquire))
                    .unwrap_or(start % len);
                (idx, Arc::clone(&self.slots[idx]).lock_owned().await)
            }
        }
    }

    async fn race_growth(
        &self,
        idx: usize,
        mut guard: SlotGuard,
        busy_idx: usize,
    ) -> (usize, SlotGuard) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let launch = Arc::clone(&self.launch);
        let live = Arc::clone(&self.live[idx]);
        tokio::spawn(async move {
            let node_id = launch.runtime_id.clone();
            if let Ok(mut worker) = spawn_worker(&launch, &node_id) {
                if probe(&mut worker, &node_id).await.is_ok() {
                    *guard = Some(worker);
                    live.store(true, Ordering::Release);
                } else {
                    let _ = worker.child.start_kill();
                }
            }
            // If the request already took the busy worker, the new one simply stays in its slot.
            let _ = tx.send(guard);
        });
        let busy = Arc::clone(&self.slots[busy_idx]).lock_owned();
        tokio::select! {
            guard = busy => (busy_idx, guard),
            Ok(guard) = rx => (idx, guard),
        }
    }

    /// Invokes `module_path` inside a pooled persistent worker process (zero re-spawn per step).
    /// Cancel-safe: if dropped mid-flight (timeout / client abort), only that slot's worker child
    /// is killed and evicted so the next caller can never read a stale stdout frame.
    pub async fn execute(
        &self,
        node_id: &str,
        module_path: &Path,
        input: &Value,
        ctx: &NodeContext,
    ) -> Result<Value, BlokError> {
        let (idx, mut guard) = self.acquire_slot().await;
        // Take ownership out of the Mutex while in flight; only put back on clean protocol completion.
        // The slot stays `live` while busy: that is what lets a burst wait on it instead of booting.
        let mut worker = match guard.take() {
            Some(existing) => existing,
            None => spawn_worker(&self.launch, node_id)?,
        };

        let result = send_and_recv(&mut worker, node_id, module_path, input, ctx).await;
        match result {
            Ok(outcome) => {
                *guard = Some(worker);
                self.live[idx].store(true, Ordering::Release);
                outcome
            }
            Err(transport_err) => {
                self.live[idx].store(false, Ordering::Release);
                let _ = worker.child.start_kill();
                Err(transport_err)
            }
        }
    }
}

impl PersistentLocalWorker {
    /// Starts the first worker process ahead of traffic and waits for its first protocol frame.
    pub async fn prewarm(&self) -> Result<(), BlokError> {
        let Some(slot) = self.slots.first() else {
            return Ok(());
        };
        let mut guard = slot.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let node_id = self.launch.runtime_id.clone();
        let mut worker = spawn_worker(&self.launch, &node_id)?;
        match probe(&mut worker, &node_id).await {
            Ok(()) => {
                *guard = Some(worker);
                self.live[0].store(true, Ordering::Release);
                Ok(())
            }
            Err(err) => {
                let _ = worker.child.start_kill();
                Err(err)
            }
        }
    }
}

/// Round-trips a request for no module: every bootstrap answers it with an `invalid_handler`
/// frame, which proves the process is up and speaking the protocol.
async fn probe(worker: &mut RunningWorker, node_id: &str) -> Result<(), BlokError> {
    let payload = "{\"module\":\"\",\"input\":{},\"ctx\":{\"runId\":\"\",\"nodeId\":\"\",\"connections\":{}}}\n";
    worker
        .stdin
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| BlokError::unexpected(format!("write worker stdin: {e}"), node_id))?;
    worker
        .stdin
        .flush()
        .await
        .map_err(|e| BlokError::unexpected(format!("flush worker stdin: {e}"), node_id))?;
    read_frame(&mut worker.stdout, node_id).await.map(|_| ())
}

fn spawn_worker(launch: &WorkerLaunch, node_id: &str) -> Result<RunningWorker, BlokError> {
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
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| BlokError::unexpected("worker stdin unavailable", node_id))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BlokError::unexpected("worker stdout unavailable", node_id))?;
    Ok(RunningWorker {
        child,
        stdin,
        stdout: BufReader::new(stdout),
    })
}

async fn send_and_recv(
    worker: &mut RunningWorker,
    node_id: &str,
    module_path: &Path,
    input: &Value,
    ctx: &NodeContext,
) -> Result<Result<Value, BlokError>, BlokError> {
    let module_str = module_path.to_str().ok_or_else(|| {
        BlokError::invalid_input("Non-UTF8 module path for local node handler", node_id)
    })?;
    let req = WorkerRequest {
        ctx: WorkerCtx {
            connections: &ctx.connections,
            node_id: &ctx.contract.id,
            run_id: ctx.run_id.as_deref(),
        },
        input,
        module: module_str,
    };
    write_line(&mut worker.stdin, &req, node_id).await?;

    let resp = loop {
        let (line, start) = read_frame(&mut worker.stdout, node_id).await?;
        let frame: WorkerResponse = serde_json::from_slice(&line[start..]).map_err(|e| {
            let preview: String = String::from_utf8_lossy(&line[start..])
                .chars()
                .take(160)
                .collect();
            BlokError::unexpected(
                format!("invalid worker JSON response ({e}): {preview}"),
                node_id,
            )
        })?;
        if frame.call.is_none() {
            break frame;
        }
        let reply = answer_call(&frame, ctx).await;
        write_line(&mut worker.stdin, &reply, node_id).await?;
    };
    if resp.ok {
        Ok(Ok(resp.output.unwrap_or_else(|| json!({}))))
    } else {
        let code = resp.code.unwrap_or_else(|| "node_runtime_error".to_owned());
        let msg = resp
            .message
            .unwrap_or_else(|| "local node handler failed".to_owned());
        Ok(Err(ctx.fail(&code, msg)))
    }
}

/// Answers a worker's call frame. `ctx.sql` reaches the database only when the engine lent it,
/// that is when the node's contract declares `effects: ["db"]` (ADR 0020).
async fn answer_call(frame: &WorkerResponse, ctx: &NodeContext) -> CallReply {
    let refuse = |code: &'static str, message: String| CallReply::Refused {
        code,
        message,
        ok: false,
    };
    if frame.call.as_deref() != Some("sql") {
        return refuse(
            "unknown_call",
            format!(
                "The Blok host has no \"{}\" call.",
                frame.call.as_deref().unwrap_or_default()
            ),
        );
    }
    let Some(gateway) = &ctx.sql else {
        if ctx
            .contract
            .effects
            .iter()
            .any(|e| e == "db" || e == DB_READ)
        {
            return refuse(
                "sql_unavailable",
                "This Blok host has no database for ctx.sql.".to_owned(),
            );
        }
        return refuse(
            "capability_denied",
            format!(
                "{} must declare effects: [\"db\"] in its contract to use ctx.sql ([\"db.read\"] to only read).",
                ctx.contract.id
            ),
        );
    };
    match gateway.run(&frame.statements).await {
        Ok(results) => CallReply::Done { ok: true, results },
        Err(err) => refuse("sql_error", err.message),
    }
}

async fn write_line(
    stdin: &mut ChildStdin,
    value: &impl Serialize,
    node_id: &str,
) -> Result<(), BlokError> {
    let mut line = serde_json::to_vec(value)
        .map_err(|e| BlokError::unexpected(format!("encode worker line: {e}"), node_id))?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|e| BlokError::unexpected(format!("write worker stdin: {e}"), node_id))?;
    stdin
        .flush()
        .await
        .map_err(|e| BlokError::unexpected(format!("flush worker stdin: {e}"), node_id))
}

/// Reads stdout until the next protocol frame (`\x1e{..}\n`): the line, and where the frame starts
/// in it. Bytes before the marker are user output (a stray `print`, native code writing to fd 1)
/// and are forwarded to stderr.
async fn read_frame(
    stdout: &mut BufReader<ChildStdout>,
    node_id: &str,
) -> Result<(Vec<u8>, usize), BlokError> {
    loop {
        let mut line_buf = Vec::new();
        let n = (&mut *stdout)
            .take(MAX_RESPONSE_LINE_BYTES)
            .read_until(b'\n', &mut line_buf)
            .await
            .map_err(|e| BlokError::unexpected(format!("read worker stdout: {e}"), node_id))?;
        if n == 0 {
            return Err(BlokError::unexpected(
                "persistent worker exited before returning a response",
                node_id,
            ));
        }
        if line_buf.last() != Some(&b'\n') && n as u64 >= MAX_RESPONSE_LINE_BYTES {
            return Err(BlokError::unexpected(
                "persistent worker response exceeded maximum line size",
                node_id,
            ));
        }
        let Some(marker) = line_buf.iter().position(|b| *b == FRAME_MARKER) else {
            forward_user_output(&line_buf);
            continue;
        };
        forward_user_output(&line_buf[..marker]);
        return Ok((line_buf, marker + 1));
    }
}

fn forward_user_output(bytes: &[u8]) {
    use std::io::Write as _;
    if bytes.is_empty() {
        return;
    }
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    if bytes.last() != Some(&b'\n') {
        let _ = err.write_all(b"\n");
    }
    let _ = err.flush();
}

/// What a hot reload of one language's workers did (`blokctl dev`).
#[derive(Debug)]
pub enum Reload {
    /// Fresh workers built from the files on disk now serve every new request.
    Swapped,
    /// No worker of that language was running: the next request starts from the files on disk.
    NotRunning,
    /// The edited files do not build or check: the previous workers keep serving.
    KeptPrevious(BlokError),
    /// The build failed and there was no good build to keep: that language's nodes report this.
    Failed(BlokError),
}

/// Shared pool maintaining one persistent worker pool per runtime (keyed by runtime id).
#[derive(Debug, Default)]
pub struct LocalWorkerPool {
    workers: Mutex<BTreeMap<String, Arc<PersistentLocalWorker>>>,
}

impl LocalWorkerPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn worker_for(&self, launch: &Arc<WorkerLaunch>) -> Arc<PersistentLocalWorker> {
        let mut map = self.workers.lock().await;
        Arc::clone(
            map.entry(launch.runtime_id.clone())
                .or_insert_with(|| Arc::new(PersistentLocalWorker::new(Arc::clone(launch)))),
        )
    }

    /// Replaces the workers of `kind` with fresh processes, so edited handlers are imported again.
    /// `changed` files are syntax-checked first and the new pool's first worker answers before the
    /// swap. Requests already running finish on the old processes, which exit after the last one.
    pub async fn reload(&self, kind: LocalWorkerKind, changed: &[PathBuf]) -> Reload {
        let runtime_id = kind.runtime_id();
        let running = self
            .workers
            .lock()
            .await
            .get(runtime_id)
            .map(|worker| Arc::clone(&worker.launch));
        let Some(launch) = running else {
            return Reload::NotRunning;
        };
        for path in changed {
            if let Err(err) = check_handler_syntax(runtime_id, path).await {
                return Reload::KeptPrevious(err);
            }
        }
        let fresh = Arc::new(PersistentLocalWorker::new(launch));
        if let Err(err) = fresh.prewarm().await {
            return Reload::KeptPrevious(err);
        }
        self.workers
            .lock()
            .await
            .insert(runtime_id.to_owned(), fresh);
        Reload::Swapped
    }
}

/// `NodeHandler` executing a local handler file (any language) inside a shared `LocalWorkerPool`.
pub struct LocalScriptNodeHandler {
    contract: NodeContract,
    launch: Arc<WorkerLaunch>,
    module_path: PathBuf,
    pool: Arc<LocalWorkerPool>,
}

impl std::fmt::Debug for LocalScriptNodeHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalScriptNodeHandler")
            .field("id", &self.contract.id)
            .field("runtime", &self.launch.runtime_id)
            .field("module_path", &self.module_path)
            .finish_non_exhaustive()
    }
}

impl LocalScriptNodeHandler {
    pub fn new(
        contract: NodeContract,
        launch: Arc<WorkerLaunch>,
        module_path: PathBuf,
        pool: Arc<LocalWorkerPool>,
    ) -> Self {
        Self {
            contract,
            launch,
            module_path,
            pool,
        }
    }
}

#[async_trait]
impl NodeHandler for LocalScriptNodeHandler {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let worker = self.pool.worker_for(&self.launch).await;
        worker
            .execute(&self.contract.id, &self.module_path, &input, ctx)
            .await
    }
}

/// Discovers a sibling executable file next to `<stem>.contract.json` (`.ts`, `.mjs`, `.js`, `.py`).
pub fn discover_local_handler(
    contract_path: &Path,
    prefer_bun: bool,
) -> Option<(LocalWorkerKind, PathBuf)> {
    let file_name = contract_path.file_name()?.to_str()?;
    let stem = file_name.strip_suffix(".contract.json")?;
    let parent = contract_path.parent()?;

    let ts = parent.join(format!("{stem}.ts"));
    if ts.is_file() {
        let kind = if prefer_bun {
            LocalWorkerKind::Bun
        } else {
            LocalWorkerKind::NodeJs
        };
        return Some((kind, ts));
    }
    for ext in ["mjs", "js"] {
        let p = parent.join(format!("{stem}.{ext}"));
        if p.is_file() {
            let kind = if prefer_bun {
                LocalWorkerKind::Bun
            } else {
                LocalWorkerKind::NodeJs
            };
            return Some((kind, p));
        }
    }
    let py = parent.join(format!("{stem}.py"));
    if py.is_file() {
        return Some((LocalWorkerKind::Python3, py));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use blok_domain::JsonSchema;
    use blok_engine::{NoopLogger, SqlGateway};
    use std::collections::BTreeSet;
    use std::time::Duration;

    /// A host that answers `ctx.sql` only once every request it expects is waiting on it.
    struct AllAtOnce(tokio::sync::Barrier);

    #[async_trait]
    impl SqlGateway for AllAtOnce {
        async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            self.0.wait().await;
            Ok(vec![SqlResult::default(); statements.len()])
        }

        async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            self.run(statements).await
        }
    }

    /// A worker holds its slot while it waits on the host, so on one CPU the pool must still let
    /// eight requests wait on the database at once (two per CPU never would: the host waits).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_cpu_serves_eight_requests_waiting_on_the_host_at_once() {
        let dir = std::env::temp_dir().join(format!("blok-pool-wait-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("wait.py");
        std::fs::write(
            &script,
            "import os\ndef execute(inp, ctx):\n    ctx['sql']('SELECT 1', [])\n    return {'pid': os.getpid()}\n",
        )
        .unwrap();
        let launch = Arc::new(LocalWorkerKind::Python3.launch());
        let pool = Arc::new(PersistentLocalWorker::with_pool_size(
            launch,
            pool_size_for(1),
        ));

        let host: Arc<dyn SqlGateway> = Arc::new(AllAtOnce(tokio::sync::Barrier::new(8)));
        let mut calls = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let (pool, script, host) = (Arc::clone(&pool), script.clone(), Arc::clone(&host));
            calls.spawn(async move {
                let contract = NodeContract::new(
                    "test/wait@1",
                    JsonSchema::object(BTreeMap::new(), vec![]),
                    JsonSchema::object(BTreeMap::new(), vec![]),
                );
                let mut ctx = NodeContext::new(contract, Arc::new(NoopLogger));
                ctx.sql = Some(host);
                let out = pool.execute("test/wait@1", &script, &json!({}), &ctx).await;
                out.unwrap()["pid"].as_u64().unwrap()
            });
        }
        let pids = tokio::time::timeout(Duration::from_secs(20), async {
            let mut pids = BTreeSet::new();
            while let Some(pid) = calls.join_next().await {
                pids.insert(pid.unwrap());
            }
            pids
        })
        .await
        .expect("eight requests never waited on the host at once");
        assert_eq!(pids.len(), 8, "one worker per request waiting on the host");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pool_reuses_one_worker_sequentially_and_scales_on_parallel_burst() {
        let dir = std::env::temp_dir().join(format!("blok-pool-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("pid.py");
        std::fs::write(
            &script,
            "import os, time\ndef execute(inp, ctx):\n    time.sleep(inp.get('sleep', 0))\n    return {'pid': os.getpid()}\n",
        )
        .unwrap();

        let make_ctx = || {
            let contract = NodeContract::new(
                "test/pid@1",
                JsonSchema::object(BTreeMap::new(), vec![]),
                JsonSchema::object(BTreeMap::new(), vec![]),
            );
            NodeContext::new(contract, Arc::new(NoopLogger))
        };
        let worker = Arc::new(PersistentLocalWorker::with_pool_size(
            Arc::new(LocalWorkerKind::Python3.launch()),
            2,
        ));

        // Sequential calls MUST reuse the exact same worker PID (zero extra RAM).
        let ctx = make_ctx();
        let a = worker
            .execute("test/pid@1", &script, &json!({}), &ctx)
            .await
            .unwrap();
        let b = worker
            .execute("test/pid@1", &script, &json!({}), &ctx)
            .await
            .unwrap();
        assert_eq!(a["pid"], b["pid"]);

        // Parallel burst of 2 blocking calls MUST fan out across both slots (2 distinct PIDs).
        let (w1, w2) = (Arc::clone(&worker), Arc::clone(&worker));
        let (s1, s2) = (script.clone(), script.clone());
        let (c1, c2) = (make_ctx(), make_ctx());
        let sleep_inp = json!({ "sleep": 0.15 });
        let (r1, r2) = tokio::join!(
            w1.execute("test/pid@1", &s1, &sleep_inp, &c1),
            w2.execute("test/pid@1", &s2, &sleep_inp, &c2),
        );
        assert_ne!(r1.unwrap()["pid"], r2.unwrap()["pid"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
