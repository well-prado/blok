//! Persistent local multi-runtime worker pool (`node`, `bun`, `python3`) over NDJSON stdio.
//!
//! Enforces the zero process-per-step rule: at most ONE long-lived worker process is spawned
//! lazily per runtime kind and reused across all invocations. User stdout (`console.log` / `print`)
//! is redirected to stderr so the JSON protocol stream on stdout is never corrupted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, ErrorCategory, NodeContract, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3,
};
use blok_engine::{NodeContext, NodeHandler};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

const JS_WORKER_SCRIPT: &str = r#"
import readline from "node:readline";
import { pathToFileURL } from "node:url";

const protoOut = process.stdout;
console.log = (...args) => process.stderr.write(args.join(" ") + "\n");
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
      protoOut.write(JSON.stringify({ ok: false, code: "invalid_handler", message: `Module ${req.module} must export a default or execute(input, ctx) function.` }) + "\n");
      continue;
    }
    const output = await fn(req.input, req.ctx);
    protoOut.write(JSON.stringify({ ok: true, output: output ?? {} }) + "\n");
  } catch (err) {
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    protoOut.write(JSON.stringify({ ok: false, code, message }) + "\n");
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
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Persistent single-process worker handle (lazy-started and auto-restarted if exited).
pub struct PersistentLocalWorker {
    kind: LocalWorkerKind,
    state: Mutex<Option<RunningWorker>>,
}

impl std::fmt::Debug for PersistentLocalWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentLocalWorker")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl PersistentLocalWorker {
    pub fn new(kind: LocalWorkerKind) -> Self {
        Self {
            kind,
            state: Mutex::new(None),
        }
    }

    /// Invokes `module_path` inside the persistent worker process (zero re-spawn per step).
    pub async fn execute(
        &self,
        node_id: &str,
        module_path: &Path,
        input: &Value,
        ctx: &NodeContext,
    ) -> Result<Value, BlokError> {
        let mut guard = self.state.lock().await;
        if guard.is_none() {
            *guard = Some(spawn_worker(self.kind, node_id)?);
        }
        let worker = guard.as_mut().ok_or_else(|| {
            BlokError::unexpected("worker process state unexpectedly empty", node_id)
        })?;

        let result = send_and_recv(worker, node_id, module_path, input, ctx).await;
        match result {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(node_err)) => Err(node_err),
            Err(transport_err) => {
                *guard = None;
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
        _child: child,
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

    let mut line = String::new();
    let n = worker
        .stdout
        .read_line(&mut line)
        .await
        .map_err(|e| BlokError::unexpected(format!("read worker stdout: {e}"), node_id))?;
    if n == 0 {
        return Err(BlokError::unexpected(
            "persistent worker exited before returning a response",
            node_id,
        ));
    }

    let resp: WorkerResponse = serde_json::from_str(&line).map_err(|e| {
        BlokError::unexpected(
            format!("invalid worker JSON response ({e}): {line}"),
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
