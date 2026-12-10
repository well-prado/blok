//! Persistent local multi-runtime worker pool (`node`, `bun`, `python3`) over NDJSON stdio.
//!
//! Enforces the zero process-per-step rule: at most ONE long-lived worker process is spawned
//! lazily per runtime kind and reused across all invocations. User stdout (`console.log` / `print`)
//! is redirected to stderr so the JSON protocol stream on stdout is never corrupted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use blok_domain::{
    BlokError, ErrorCategory, NodeContract, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3,
};
use blok_engine::{NodeContext, NodeHandler};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

const MAX_RESPONSE_LINE_BYTES: u64 = 16 * 1024 * 1024;

const JS_WORKER_SCRIPT: &str = r#"
import readline from "node:readline";
import { pathToFileURL } from "node:url";

const protoWrite = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => process.stderr.write(args.join(" ") + "\n");
console.info = console.log;
console.debug = console.log;
const cache = new Map();
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });

for await (const line of rl) {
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
      protoWrite(JSON.stringify({ ok: false, code: "invalid_handler", message: `Module ${req.module} must export a default or execute(input, ctx) function.` }) + "\n");
      continue;
    }
    const output = await fn(req.input, req.ctx);
    protoWrite(JSON.stringify({ ok: true, output: output ?? {} }) + "\n");
  } catch (err) {
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    protoWrite(JSON.stringify({ ok: false, code, message }) + "\n");
  }
}
"#;

const PYTHON_WORKER_SCRIPT: &str = r#"
import importlib.util, json, sys

proto_out = sys.stdout
sys.stdout = sys.stderr
cache = {}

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

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        mod = load_mod(req["module"])
        fn = getattr(mod, "execute", None) or getattr(mod, "run", None)
        if not callable(fn):
            proto_out.write(json.dumps({"ok": False, "code": "invalid_handler", "message": f"Module {req['module']} must define execute(input, ctx)."}) + "\n")
            proto_out.flush()
            continue
        out = fn(req["input"], req["ctx"])
        proto_out.write(json.dumps({"ok": True, "output": out if out is not None else {}}) + "\n")
        proto_out.flush()
    except Exception as exc:
        code = getattr(exc, "code", None)
        if not isinstance(code, str) or not code:
            code = "node_runtime_error"
        proto_out.write(json.dumps({"ok": False, "code": code, "message": str(exc)}) + "\n")
        proto_out.flush()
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

    fn spawn_command(self) -> Command {
        let mut cmd = Command::new(self.binary());
        match self {
            Self::NodeJs => {
                cmd.args(["--input-type=module", "-e", JS_WORKER_SCRIPT]);
            }
            Self::Bun => {
                cmd.args(["-e", JS_WORKER_SCRIPT]);
            }
            Self::Python3 => {
                cmd.args(["-u", "-c", PYTHON_WORKER_SCRIPT]);
            }
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        cmd
    }
}

#[derive(Debug, Serialize)]
struct WorkerRequest<'a> {
    module: &'a str,
    input: &'a Value,
    ctx: Value,
}

#[derive(Debug, Deserialize)]
struct WorkerResponse {
    ok: bool,
    output: Option<Value>,
    code: Option<String>,
    message: Option<String>,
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

/// Persistent lazy-scaled worker pool for one runtime kind (reuses idle processes,
/// spawns up to `pool_size` workers on concurrent bursts, auto-restarts on transport failure).
pub struct PersistentLocalWorker {
    kind: LocalWorkerKind,
    slots: Vec<Mutex<Option<RunningWorker>>>,
    next_slot: AtomicUsize,
}

impl std::fmt::Debug for PersistentLocalWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentLocalWorker")
            .field("kind", &self.kind)
            .field("pool_size", &self.slots.len())
            .finish_non_exhaustive()
    }
}

fn default_pool_size() -> usize {
    if let Ok(raw) = std::env::var("BLOK_WORKER_POOL_SIZE")
        && let Ok(parsed) = raw.trim().parse::<usize>()
    {
        return parsed.clamp(1, 16);
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4))
}

impl PersistentLocalWorker {
    pub fn new(kind: LocalWorkerKind) -> Self {
        Self::with_pool_size(kind, default_pool_size())
    }

    pub fn with_pool_size(kind: LocalWorkerKind, pool_size: usize) -> Self {
        let count = pool_size.clamp(1, 16);
        let slots = (0..count).map(|_| Mutex::new(None)).collect();
        Self {
            kind,
            slots,
            next_slot: AtomicUsize::new(0),
        }
    }

    async fn acquire_slot(&self) -> tokio::sync::MutexGuard<'_, Option<RunningWorker>> {
        // Prefer an idle already-spawned worker so sequential traffic keeps RAM at 1 process.
        let mut first_empty = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Ok(guard) = slot.try_lock() {
                if guard.is_some() {
                    return guard;
                }
                if first_empty.is_none() {
                    first_empty = Some(idx);
                }
            }
        }
        if let Some(idx) = first_empty
            && let Ok(guard) = self.slots[idx].try_lock()
        {
            return guard;
        }
        let idx = self.next_slot.fetch_add(1, Ordering::Relaxed) % self.slots.len();
        self.slots[idx].lock().await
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
        let mut guard = self.acquire_slot().await;
        // Take ownership out of the Mutex while in flight; only put back on clean protocol completion.
        let mut worker = match guard.take() {
            Some(existing) => existing,
            None => spawn_worker(self.kind, node_id)?,
        };

        let result = send_and_recv(&mut worker, node_id, module_path, input, ctx).await;
        match result {
            Ok(Ok(val)) => {
                *guard = Some(worker);
                Ok(val)
            }
            Ok(Err(node_err)) => {
                *guard = Some(worker);
                Err(node_err)
            }
            Err(transport_err) => {
                let _ = worker.child.start_kill();
                Err(transport_err)
            }
        }
    }
}

fn spawn_worker(kind: LocalWorkerKind, node_id: &str) -> Result<RunningWorker, BlokError> {
    let mut child = kind.spawn_command().spawn().map_err(|e| {
        BlokError::new(
            "missing_host_runtime",
            format!(
                "Failed to start persistent {} worker ({}): {e}. Ensure `{}` is installed and on PATH.",
                kind.runtime_id(),
                kind.binary(),
                kind.binary()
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
        module: module_str,
        input,
        ctx: json!({
            "runId": ctx.run_id,
            "nodeId": ctx.contract.id,
            "connections": ctx.connections,
        }),
    };
    let mut payload = serde_json::to_string(&req)
        .map_err(|e| BlokError::unexpected(format!("encode worker req: {e}"), node_id))?;
    payload.push('\n');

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

    let mut line_buf = Vec::new();
    let n = (&mut worker.stdout)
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
    let line = String::from_utf8(line_buf)
        .map_err(|e| BlokError::unexpected(format!("worker stdout invalid UTF-8: {e}"), node_id))?;

    let resp: WorkerResponse = serde_json::from_str(&line).map_err(|e| {
        let preview: String = line.chars().take(160).collect();
        BlokError::unexpected(
            format!("invalid worker JSON response ({e}): {preview}"),
            node_id,
        )
    })?;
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

/// Shared pool maintaining at most one persistent worker per local runtime kind.
#[derive(Debug, Default)]
pub struct LocalWorkerPool {
    workers: Mutex<BTreeMap<LocalWorkerKind, Arc<PersistentLocalWorker>>>,
}

impl LocalWorkerPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn worker_for(&self, kind: LocalWorkerKind) -> Arc<PersistentLocalWorker> {
        let mut map = self.workers.lock().await;
        Arc::clone(
            map.entry(kind)
                .or_insert_with(|| Arc::new(PersistentLocalWorker::new(kind))),
        )
    }
}

/// `NodeHandler` executing a local `.mjs`/`.js`/`.ts`/`.py` module inside a shared `LocalWorkerPool`.
pub struct LocalScriptNodeHandler {
    contract: NodeContract,
    kind: LocalWorkerKind,
    module_path: PathBuf,
    pool: Arc<LocalWorkerPool>,
}

impl std::fmt::Debug for LocalScriptNodeHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalScriptNodeHandler")
            .field("id", &self.contract.id)
            .field("kind", &self.kind)
            .field("module_path", &self.module_path)
            .finish_non_exhaustive()
    }
}

impl LocalScriptNodeHandler {
    pub fn new(
        contract: NodeContract,
        kind: LocalWorkerKind,
        module_path: PathBuf,
        pool: Arc<LocalWorkerPool>,
    ) -> Self {
        Self {
            contract,
            kind,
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
        let worker = self.pool.worker_for(self.kind).await;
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
    use blok_engine::NoopLogger;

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
            LocalWorkerKind::Python3,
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
