//! Persistent local workers over NDJSON stdio (ADR 0019).
//!
//! Enforces the zero process-per-step rule: long-lived worker processes are spawned lazily per
//! runtime and reused across all invocations. Every language speaks the same protocol:
//!
//! - request line (stdin): `{"ctx": {attempt, connections, nodeId, now, runId, stepKey, stepStarts, traceparent}, "id": n, "input": {..}, "module": "<abs path>"}`
//! - response frame (stdout): `\x1e` + `{"ok": true, "output": ..}` or `{"ok": false, "code", "message"}` + `\n`
//! - call frame (stdout): `\x1e` + `{"call": "sql", "statements": [..]}` + `\n`, answered on stdin
//! - stop line (stdin): `{"id": n, "stop": true}`, to a worker that takes many requests at once: the
//!   request need not go on (BLOK-463). In any other its handler asks, with a `"call": "stopped"` frame
//!
//! The leading ASCII record separator (`\x1e`) marks protocol frames; any other stdout bytes are user
//! output and are forwarded to stderr, so a stray `print` can never corrupt the stream. A worker
//! that echoes the request's `id` in its frames takes many requests at once (ADR 0025).

mod launcher;
mod output;
mod pool;
mod protocol;
mod scripts;
mod telling;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3};
use blok_engine::{NodeContext, NodeHandler};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::Mutex;

pub use output::{WorkerOutputSink, set_worker_output_sink};
pub use pool::{
    CODE_INPUT_TOO_LARGE, CODE_OUTPUT_TOO_LARGE, CODE_WORKER_LOST, PersistentLocalWorker,
};
use scripts::{JS_WORKER_SCRIPT, PYTHON_WORKER_SCRIPT};

use crate::syntax_check::check_handler_syntax;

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
    /// At most this many processes, for a launch that costs more than a process (a VM, ADR 0026).
    pub max_processes: Option<usize>,
    /// Variables set in the worker's environment, such as `BLOK_MODE` (`serve` or `test`).
    pub env: Vec<(String, String)>,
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
            max_processes: None,
            env: Vec::new(),
        }
    }

    /// The same launch with `name=value` in the worker's environment.
    #[must_use]
    pub fn with_env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.to_owned(), value.to_owned()));
        self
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
        // Handlers reach the database through `ctx.sql` and their secrets through the
        // connections their contract declares, never with the server's own credentials: a
        // handler (or a package it imports) that reads the environment finds none of them.
        without_server_secrets(&mut cmd);
        speak_utf8(&mut cmd);
        for (name, value) in &self.env {
            cmd.env(name, value);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(output::stderr())
            .kill_on_drop(true);
        die_with_host(&mut cmd);
        cmd
    }
}

/// A worker dies with the host, even one killed with SIGKILL, which runs no destructor (BLOK-182).
/// Linux sends it SIGKILL when the thread that started it ends, so every worker starts on one that
/// lives as long as the process (`launcher`); a runtime that ends kills its workers anyway
/// (`kill_on_drop`). Elsewhere a worker exits when its stdin closes, which every
/// worker loop reads between requests, so only one stuck in a handler outlives the host there.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn die_with_host(cmd: &mut Command) {
    let host = std::process::id();
    // SAFETY: the closure runs in the forked child before exec and only makes two syscalls, both
    // async-signal-safe; it touches no lock and allocates nothing (its error is a raw OS code).
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The host died before the signal was set: the child is already an orphan.
            if u32::try_from(libc::getppid()).ok() != Some(host) {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn die_with_host(_: &mut Command) {}

/// Gives `cmd` a UTF-8 locale when the environment names none (a container, a service, a CI job): with
/// the C locale Ruby reads its input as ASCII and fails at the first accent, and `javac` and
/// `kotlinc` cannot open a project in a folder with one (BLOK-654).
pub(crate) fn speak_utf8(cmd: &mut Command) {
    let value = if cfg!(target_os = "macos") {
        "UTF-8"
    } else {
        "C.UTF-8"
    };
    if !cfg!(windows)
        && let Some(name) = locale_to_set(|name| std::env::var(name).ok())
    {
        cmd.env(name, value);
    }
}

/// The variable that must change for text to be UTF-8, if any: `LC_ALL` wins over `LC_CTYPE`, which
/// wins over `LANG`.
fn locale_to_set(lookup: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let set = |name| lookup(name).filter(|value| !value.is_empty());
    let all = set("LC_ALL");
    let to_set = if all.is_some() { "LC_ALL" } else { "LC_CTYPE" };
    let used = all.or_else(|| set("LC_CTYPE")).or_else(|| set("LANG"));
    let is_utf8 = used.is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("utf-8") || value.contains("utf8")
    });
    (!is_utf8).then_some(to_set)
}

/// Starts `cmd` without the server's own secrets: for a program that runs the app's code.
pub fn without_server_secrets(cmd: &mut Command) {
    for name in SERVER_SECRETS {
        cmd.env_remove(name);
    }
}

/// Keeps this process's environment and memory from the code it runs (BLOK-370). The workers have
/// the server's user, so a handler could read `/proc/<parent>/environ` and find there the secrets
/// its own environment lacks. A process that is not dumpable gives those files to root alone, and
/// takes no debugger of the same user. The programs it starts are ordinary again once they run.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn hide_from_own_user() -> std::io::Result<()> {
    // SAFETY: this prctl option takes one integer and touches no memory of the caller.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Only Linux has `/proc`; production images run on it.
#[cfg(not(target_os = "linux"))]
pub fn hide_from_own_user() -> std::io::Result<()> {
    Ok(())
}

/// The server's own secrets, kept out of every handler worker's environment.
const SERVER_SECRETS: [&str; 18] = [
    "BLOK_JOURNAL_KEY",
    "BLOK_JOURNAL_PREVIOUS_KEYS",
    "BLOK_SECRETS_KEY",
    "DATABASE_URL",
    "BLOK_JWT_SECRET",
    "BLOK_JWT_PREVIOUS_SECRETS",
    "BLOK_CONNECTIONS_JSON",
    "BLOK_METRICS_TOKEN",
    "BLOK_OTLP_INGEST_TOKEN",
    "BLOK_ORIGIN_SECRET",
    "BLOK_ORIGIN_SECRET_NEXT",
    "BLOK_PROTECTION_SECRET",
    "BLOK_CLOUD_TOKEN",
    "BLOK_WAKE_TOKEN",
    "BLOK_FREEZE_TOKEN",
    "BLOK_EDGE_ADMIN_TOKEN",
    // The connection stores (CLOUD-21): retired root keys of the `db` store, and the token the
    // `cloud` store fetches connections with (`BLOK_SECRETS_KEY` is above).
    "BLOK_SECRETS_PREVIOUS_KEYS",
    "BLOK_CONNECTIONS_TOKEN",
];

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
            .map(|worker| Arc::clone(worker.launch()));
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
mod faults;
#[cfg(test)]
mod kv_tests;
#[cfg(test)]
mod launcher_tests;
#[cfg(test)]
mod oversized;
#[cfg(test)]
mod telling_tests;
#[cfg(test)]
mod tests;
