//! `blokctl test --faults <workflow id> [--input '{..}']` (CLOUD-37): runs one of the project's
//! workflows under every fault the fault kit (`blok_engine::testkit`) has — a crash before and
//! after each step with effects, a step delivered twice, a lost lease, a step failing for good,
//! an undo delivered twice — on the project's real nodes, a fresh test database and a memory
//! journal, and fails when a run did not end once, ran a step with effects twice or failed an undo.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use blok_domain::{BlokError, Principal};
use blok_engine::RunJournal;
use blok_engine::testkit::{FaultKit, FaultReport, run_with_faults};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

use crate::commands::node_test::{BenchSite, NodeTestFile, TestBench, test_workers};
use crate::project::BlokProjectConfig;

/// The code `blokctl test --faults` fails with when a plan broke a promise.
pub const CODE_FAULT_TESTS_FAILED: &str = "fault_tests_failed";

pub async fn cmd_test_faults(
    project_dir: &Path,
    workflow: &str,
    input: Option<&str>,
    auth: Option<&str>,
    as_json: bool,
    database: Option<&str>,
) -> Result<String, BlokError> {
    let input: Value = match input {
        Some(raw) => serde_json::from_str(raw).map_err(|e| {
            BlokError::invalid_input(format!("--input is not JSON: {e}"), "cli.test")
        })?,
        None => json!({}),
    };
    let project = BlokProjectConfig::load(project_dir)?;
    let workers = test_workers();
    let site = BenchSite {
        dir: project_dir,
        project: &project,
        workers: &workers,
        database,
    };
    let journal: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
    let mut kit = FaultKit::new(Arc::clone(&journal), 1_000_000);
    if let Some(subject) = auth {
        kit = kit.with_auth(Principal {
            subject: subject.to_owned(),
            tenant_id: None,
            roles: vec!["user".to_owned()],
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        });
    }
    let configure = |builder: blok_engine::EngineBuilder, _: &Arc<blok_store_sql::SqlStore>| {
        builder
            .journal(Arc::clone(&journal))
            .clock(kit.clock())
            .outer_layer(kit.outer())
            .layer(kit.ledger())
    };
    let bench = TestBench::start_with(&site, &NodeTestFile::default(), true, &configure).await?;
    let (engine, _) = bench.parts();
    let report = run_with_faults(&kit, &engine, workflow, &input, "faults").await;
    drop(engine);
    bench.close().await;
    let report = report?;
    let text = if as_json {
        serde_json::to_string_pretty(&report).unwrap_or_default()
    } else {
        render(&report)
    };
    if report.ok() {
        return Ok(text);
    }
    Err(BlokError::new(
        CODE_FAULT_TESTS_FAILED,
        text,
        "cli.test",
        blok_domain::ErrorCategory::Validation,
    ))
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
    if report.steps == 0 {
        out.push_str("  (the workflow reached no step with effects: nothing to fault)\n");
    }
    out
}
