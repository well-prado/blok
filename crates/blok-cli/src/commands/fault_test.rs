//! `blokctl test --faults <workflow id> [--input '{..}']` (CLOUD-37): runs one of the project's
//! workflows under every fault the fault kit (`blok_engine::testkit`) has — a crash before and
//! after each step with effects, a step delivered twice, a lost lease, the run stopped, a step
//! failing for good, an undo delivered twice — on the project's real nodes, a fresh test database for each run
//! that also keeps its journal, and fails when a run did not end once, ran a step with effects twice or failed an undo.
//! The workflow's own test file lends its connections and setup, as it does to `blokctl test`; a
//! clean run that fails fails the command, with no plan run.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, Principal};
use blok_engine::testkit::{FaultKit, FaultOutcome, FaultReport, FaultStage, run_with_faults_on};
use blok_engine::{Engine, RunJournal};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::commands::engine_loader::SharedWorkers;
use crate::commands::live_report::Live;
use crate::commands::node_test::{BenchSite, NodeTestFile, TestBench, test_workers};
use crate::commands::node_test_http::with_fake_http;
use crate::commands::workflow_test::{read_workflow_test, workflow_tests};
use crate::project::{BlokProjectConfig, load_project_units};

/// The code `blokctl test --faults` fails with when a plan broke a promise.
pub const CODE_FAULT_TESTS_FAILED: &str = "fault_tests_failed";

/// What `--faults` runs, and how.
#[derive(Debug, Clone, Copy)]
pub struct FaultRun<'a> {
    pub workflow: &'a str,
    /// JSON; `-` reads it from stdin, where no other user of the machine sees it.
    pub input: Option<&'a str>,
    pub auth: Option<&'a str>,
    pub as_json: bool,
    pub database: Option<&'a str>,
    pub live: Live,
}

pub async fn cmd_test_faults(project_dir: &Path, run: FaultRun<'_>) -> Result<String, BlokError> {
    let FaultRun {
        workflow,
        auth,
        as_json,
        database,
        live,
        ..
    } = run;
    let input = read_input(run.input)?;
    let project = BlokProjectConfig::load(project_dir)?;
    // Each bench puts its own database in this one's place.
    let mut kit = FaultKit::new(Arc::new(MemoryStore::new()), 1_000_000);
    if live.is_on() {
        kit = kit.told_by(Arc::new(move |total, outcome| {
            live.tell("fault", json!({ "total": total, "outcome": outcome }));
        }));
    } else if !as_json {
        kit = kit.told_by(Arc::new(progress()));
    }
    if let Some(subject) = auth {
        kit = kit.with_auth(Principal {
            subject: subject.to_owned(),
            tenant_id: None,
            roles: vec!["user".to_owned()],
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        });
    }
    // Lives until the last fault ran.
    let (file, _fake_http) = with_fake_http(lent_by_test_file(project_dir, workflow)?).await?;
    let benches = Benches {
        dir: project_dir,
        project: &project,
        database,
        live,
        file: &file,
        kit: &kit,
        held: Mutex::new((test_workers(), None)),
    };
    let report = run_with_faults_on(&kit, &benches, workflow, &input, "faults").await;
    if let (_, Some(last)) = benches.held.into_inner() {
        last.close().await;
    }
    told(&report?, as_json)
}

/// Says on stderr how many faults there are once the first ran, then each minute how many did: the
/// report comes at the end, and a slow workflow looked stuck until then (BLOK-743).
fn progress() -> impl Fn(usize, &FaultOutcome) + Send + Sync {
    let ran = std::sync::Mutex::new((0_usize, Instant::now()));
    move |total, _| {
        let mut ran = ran.lock().unwrap_or_else(PoisonError::into_inner);
        ran.0 += 1;
        if ran.0 == 1 || ran.1.elapsed() >= Duration::from_mins(1) {
            eprintln!("blok: {} of {total} faults ran", ran.0);
            ran.1 = Instant::now();
        }
    }
}

/// A bench of its own for each run, so what one wrote (an id its input gives) is not in the way of
/// the next. They share their workers.
struct Benches<'a> {
    dir: &'a Path,
    project: &'a BlokProjectConfig,
    database: Option<&'a str>,
    live: Live,
    file: &'a NodeTestFile,
    kit: &'a FaultKit,
    held: Mutex<(SharedWorkers, Option<TestBench>)>,
}

#[async_trait]
impl FaultStage for Benches<'_> {
    async fn next(&self) -> Result<Arc<Engine>, BlokError> {
        let mut held = self.held.lock().await;
        let (workers, last) = &mut *held;
        if let Some(last) = last.take() {
            last.close().await;
        }
        let site = BenchSite {
            dir: self.dir,
            project: self.project,
            workers,
            database: self.database,
            live: self.live,
            secrets: None,
        };
        // The journal is the bench's own database, so a block commits with it, as under `serve`.
        let configure = |builder: blok_engine::EngineBuilder,
                         db: &Arc<blok_store_sql::SqlStore>| {
            self.kit.use_journal(Arc::clone(db) as Arc<dyn RunJournal>);
            builder
                .clock(self.kit.clock())
                .outer_layer(self.kit.outer())
                .layer(self.kit.ledger())
        };
        let bench = TestBench::start_with(&site, self.file, true, &configure).await?;
        let (engine, _) = bench.parts();
        workers.polyglot = bench.polyglot();
        *last = Some(bench);
        Ok(engine)
    }
}

/// The report as text or JSON; an error when a fault did not end as it should.
fn told(report: &FaultReport, as_json: bool) -> Result<String, BlokError> {
    let text = if as_json {
        serde_json::to_string_pretty(report).unwrap_or_default()
    } else {
        render(report)
    };
    if report.ok() {
        return Ok(text);
    }
    Err(BlokError::new(
        CODE_FAULT_TESTS_FAILED,
        text,
        "cli.test",
        blok_domain::ErrorCategory::Validation,
    )
    .with_details(json!(report)))
}

fn read_input(given: Option<&str>) -> Result<Value, BlokError> {
    let raw = match given {
        None => return Ok(json!({})),
        Some("-") => std::io::read_to_string(std::io::stdin())
            .map_err(|e| crate::project::cli_io("read the input from stdin", &e))?,
        Some(raw) => raw.to_owned(),
    };
    serde_json::from_str(&raw)
        .map_err(|e| BlokError::invalid_input(format!("--input is not JSON: {e}"), "cli.test"))
}

/// The connections, setup and fake service of the workflow's `<name>.test.json`, or none without one.
fn lent_by_test_file(project_dir: &Path, workflow: &str) -> Result<NodeTestFile, BlokError> {
    let loaded = load_project_units(project_dir)?;
    for (id, path) in workflow_tests(&loaded) {
        let file = read_workflow_test(&path)?;
        if file.workflow.as_ref().unwrap_or(&id) == workflow {
            return Ok(NodeTestFile {
                connections: file.connections,
                setup: file.setup,
                http: file.http,
                ..NodeTestFile::default()
            });
        }
    }
    Ok(NodeTestFile::default())
}

fn render(report: &FaultReport) -> String {
    let broken = report
        .outcomes
        .iter()
        .filter(|o| !o.problems.is_empty())
        .count();
    let mut out = format!(
        "{}: clean run {}, {} steps with effects, {} undo steps, {} fault plans, {} broken\n",
        report.workflow,
        report.clean_status,
        report.steps,
        report.undos,
        report.outcomes.len(),
        broken
    );
    if let Some(error) = &report.clean_error {
        let _ = writeln!(out, "  clean run error: {error}");
    }
    if !report.clean_ok() {
        out.push_str(
            "  FAIL the clean run must end well before a fault means anything: no plan ran. Fix the \
             input (--input, --auth), or put the connections and setup it needs in the workflow's \
             <name>.test.json (saved connections are never used in a test)\n",
        );
        return out;
    }
    for outcome in &report.outcomes {
        let mark = if outcome.problems.is_empty() {
            "ok  "
        } else {
            "FAIL"
        };
        let _ = writeln!(out, "  {mark} {} -> {}", outcome.plan, outcome.status);
        for problem in &outcome.problems {
            let _ = writeln!(out, "         {problem}");
        }
    }
    for workflow in &report.not_followed {
        let _ = writeln!(
            out,
            "  (it starts {workflow} without waiting for it: test that one with its own --faults)"
        );
    }
    if report.steps == 0 {
        out.push_str("  (the workflow reached no step with effects: nothing to fault)\n");
    }
    out
}
