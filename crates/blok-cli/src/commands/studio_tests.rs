//! The tests Studio runs under `blokctl dev` (BLOK-445): this same `blokctl`, started again with
//! `--live` in the project's folder, so the answer is the one the terminal gives, and a test that
//! hangs or eats the memory takes nothing of the app with it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_registry::BlokLockfile;
use blok_server::studio_api::shelf::Checked;
use blok_server::studio_api::tests::{CANCELLED, ProjectTests, TestJob, What};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, Command};

use crate::commands::client::stop_group;
use crate::commands::node_test::{read_test_file, test_path_for};
use crate::commands::test_record::{self, TestRun};
use crate::commands::workflow_test::{read_workflow_test, workflow_test_path};
use crate::project::{LoadedProject, cli_io, load_project_units};

const NODE: &str = "studio.tests";
/// The runs a `dev` remembers.
const KEPT: usize = 20;
/// How much of what a run that broke wrote to stderr is told.
const SAID: usize = 4_000;

pub(crate) struct Tests {
    dir: PathBuf,
    jobs: Mutex<VecDeque<Arc<TestJob>>>,
    next: AtomicU64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Tests {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            jobs: Mutex::default(),
            next: AtomicU64::new(1),
        }
    }

    fn kept(&self) -> MutexGuard<'_, VecDeque<Arc<TestJob>>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn shown(&self, path: &Path) -> String {
        let inside = path.strip_prefix(&self.dir).unwrap_or(path);
        let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
        parts.join("/")
    }

    /// The nodes with something to run: cases, properties or a proof.
    fn nodes(&self, loaded: &LoadedProject) -> (Vec<Value>, Vec<String>) {
        let runs = test_record::read(&self.dir);
        let lock = BlokLockfile::load_or_default(&self.dir.join("blok.lock")).unwrap_or_default();
        let (mut files, mut untested) = (Vec::new(), Vec::new());
        for (id, path) in &loaded.contract_paths {
            let Some(contract) = loaded.contracts.get(id) else {
                continue;
            };
            let test = test_path_for(path).filter(|path| path.is_file());
            if test.is_none() && path.starts_with(self.dir.join("nodes")) {
                untested.push(id.clone());
            }
            let proof = contract.proof.is_some();
            if test.is_none() && contract.properties.is_empty() && !proof {
                continue;
            }
            let digest = test_record::digest_of(loaded, id);
            let read = test.as_deref().map(read_test_file);
            let read = read.map(|r| r.map(|f| f.cases.into_iter().map(|c| c.name).collect()));
            let mut file = self.file("node", id, test.as_deref(), read);
            let properties = contract.properties.iter().map(|p| p.name.as_str());
            file["properties"] = json!(properties.collect::<Vec<_>>());
            file["proof"] = json!(proof);
            file["proved"] = json!(lock.proofs.get(id).map(|receipt| Checked {
                ok: true,
                stale: digest != Some(receipt.node.to_string()),
                at_ms: None,
                failed: Vec::new(),
            }));
            file["last"] = json!(runs.get(id).map(|run| last(run, digest.as_deref())));
            files.push(file);
        }
        (files, untested)
    }

    /// The workflows with an http trigger, the only ones a case can call, and any test file.
    fn workflows(&self, loaded: &LoadedProject) -> Vec<Value> {
        let runs = test_record::read(&self.dir);
        let mut files = Vec::new();
        for (id, workflow) in &loaded.workflows {
            let path = loaded.workflow_paths.get(id);
            let test = path.and_then(|path| workflow_test_path(path));
            let test = test.filter(|path| path.is_file());
            let route = workflow.trigger.as_ref().is_some_and(|t| t.http.is_some());
            if test.is_none() && !route {
                continue;
            }
            let read = test.as_deref().map(read_workflow_test);
            let read = read.map(|r| r.map(|f| f.cases.into_iter().map(|c| c.name).collect()));
            let digest = test_record::digest_of(loaded, id);
            let mut file = self.file("workflow", id, test.as_deref(), read);
            file["last"] = json!(runs.get(id).map(|run| last(run, digest.as_deref())));
            files.push(file);
        }
        files
    }

    fn file(
        &self,
        kind: &str,
        id: &str,
        path: Option<&Path>,
        cases: Option<Result<Vec<String>, BlokError>>,
    ) -> Value {
        let broken = cases.as_ref().and_then(|read| read.as_ref().err());
        let broken = broken.map(|err| err.message.clone());
        json!({
            "kind": kind, "id": id, "file": path.map(|path| self.shown(path)),
            "cases": cases.and_then(Result::ok).unwrap_or_default(), "broken": broken,
        })
    }
}

fn last(run: &TestRun, digest: Option<&str>) -> Checked {
    Checked {
        ok: run.failed.is_empty(),
        stale: run.digest.as_deref() != digest,
        at_ms: Some(run.at_ms),
        failed: run.failed.clone(),
    }
}

impl ProjectTests for Tests {
    fn known(&self) -> Result<Value, BlokError> {
        let loaded = load_project_units(&self.dir)?;
        let (mut files, untested) = self.nodes(&loaded);
        files.extend(self.workflows(&loaded));
        Ok(json!({ "files": files, "untested": untested }))
    }

    fn start(&self, what: What) -> Result<Arc<TestJob>, BlokError> {
        let mut jobs = self.kept();
        if let Some(open) = jobs.iter().find(|job| !job.has_ended()) {
            let why = "Other tests are running. Wait for them, or stop them.";
            let err = BlokError::new("tests_running", why, NODE, ErrorCategory::Conflict);
            return Err(err.with_details(json!({ "run": open.id })));
        }
        let id = format!("tests_{}", self.next.fetch_add(1, Ordering::Relaxed));
        // Its databases and build leftovers go with this folder, however it ends.
        let scratch = std::env::temp_dir().join(format!("blok-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&scratch).map_err(|e| cli_io("make a folder for the tests", &e))?;
        let child = command(&self.dir, &scratch, &what).and_then(|mut command| {
            let spawned = command.spawn();
            spawned.map_err(|e| cli_io("start blokctl for the tests", &e))
        });
        let child = child.inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&scratch);
        })?;
        let job = Arc::new(TestJob::new(id, what, now_ms()));
        jobs.push_front(Arc::clone(&job));
        jobs.truncate(KEPT);
        drop(jobs);
        tokio::spawn(follow(child, Arc::clone(&job), scratch));
        Ok(job)
    }

    fn jobs(&self) -> Vec<Arc<TestJob>> {
        self.kept().iter().cloned().collect()
    }
}

/// `blokctl` as the terminal would start it, with `--live`.
fn command(dir: &Path, scratch: &Path, what: &What) -> Result<Command, BlokError> {
    let program = std::env::current_exe().map_err(|e| cli_io("find blokctl", &e))?;
    let mut command = Command::new(program);
    command.current_dir(dir);
    for name in ["TMPDIR", "TMP", "TEMP"] {
        command.env(name, scratch);
    }
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command.arg(match what {
        What::Proofs { .. } => "prove",
        _ => "test",
    });
    command.arg("--live");
    match what {
        What::Cases { only } | What::Proofs { only } => {
            command.arg("--").args(only);
        }
        What::Properties { only, seed, cases } => {
            command.arg("--properties");
            command.args(seed.map(|seed| format!("--seed={seed}")));
            command.args(cases.map(|cases| format!("--cases={cases}")));
            command.arg("--").args(only);
        }
        What::Faults { workflow, auth, .. } => {
            command.arg(format!("--faults={workflow}")).arg("--input=-");
            command.args(auth.as_ref().map(|auth| format!("--auth={auth}")));
        }
    }
    Ok(command)
}

/// Hears the run until it ends or somebody stops it.
async fn follow(mut child: Child, job: Arc<TestJob>, scratch: PathBuf) {
    if let Some(mut stdin) = child.stdin.take()
        && let What::Faults { input, .. } = &job.what
    {
        // One that ended already says why itself.
        let _ = stdin.write_all(input.to_string().as_bytes()).await;
    }
    let stderr = child.stderr.take();
    let said = tokio::spawn(async move {
        let mut said = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut said).await;
        }
        String::from_utf8_lossy(&said).into_owned()
    });
    let mut stopping = job.stopping();
    let stopped = tokio::select! {
        () = hear(&mut child, &job) => false,
        _ = stopping.wait_for(|stop| *stop) => true,
    };
    if stopped {
        stop_group(child).await;
        let why = "Somebody stopped the tests.";
        let end = json!({ "event": "end", "ok": false, "code": CANCELLED, "message": why });
        job.hear(end, now_ms());
    } else {
        let status = child.wait().await;
        // It said its `end`, unless it broke.
        if !job.has_ended() {
            // A process it left behind may hold the pipe.
            let said = tokio::time::timeout(Duration::from_secs(2), said).await;
            let said = said.ok().and_then(Result::ok).unwrap_or_default();
            let from = said.char_indices().rev().nth(SAID).map_or(0, |(at, _)| at);
            let status = status.map_or_else(|e| e.to_string(), |status| status.to_string());
            let why = format!("The tests broke ({status}). {}", said[from..].trim());
            let end = json!({ "event": "end", "ok": false, "code": "tests_broke", "message": why });
            job.hear(end, now_ms());
        }
    }
    let _ = std::fs::remove_dir_all(scratch);
}

/// Each line, until there is none.
async fn hear(child: &mut Child, job: &TestJob) {
    let Some(stdout) = child.stdout.take() else {
        return;
    };
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        // Something else a node wrote is no line of ours.
        if let Ok(line) = serde_json::from_str::<Value>(&line)
            && line["event"].is_string()
        {
            job.hear(line, now_ms());
        }
    }
}
