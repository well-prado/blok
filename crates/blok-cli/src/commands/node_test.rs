//! `blokctl test`: runs the tests every node carries beside its contract.
//!
//! A node folder holds `<name>.contract.json`, its handler, and `<name>.test.json`:
//!
//! ```json
//! {
//!   "node": "shop/charge@1",
//!   "connections": { "psp": { "key": "sk_test_1" } },
//!   "setup": [{ "sql": "INSERT INTO orders (id, total) VALUES (?, ?)", "params": ["o1", 10] }],
//!   "cases": [
//!     { "name": "charges", "input": { "orderId": "o1" }, "expect": { "output": { "ok": true } } },
//!     { "name": "refuses", "input": { "orderId": "nope" }, "expect": { "error": "order_not_found" } }
//!   ]
//! }
//! ```
//!
//! Each file runs on an engine of its own, built like `blokctl run`'s, with a fresh `SQLite`
//! database (the project's migrations applied, then `setup`) and only the connections the file
//! declares: a test never reads `.blok/connections.secret.json`, so it runs the same on a laptop,
//! in CI and in the catalog. The node is called directly, in its own language's worker, so one
//! runner covers all 13 languages. `expect.output` matches as a subset (objects may hold more
//! keys; arrays and scalars must be equal); the contract's closed `output` schema is checked by
//! the engine on every call anyway.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use blok_domain::{BlokError, DB_READ, DB_TOUCH, ErrorCategory, NodeContract};
use blok_engine::streams_source::{MessageSink, SourceFeed, SourceMessage};
use blok_engine::{
    CallOptions, EngineBuilder, MemorySecretStore, Pieces, RunJournal, SecretStore, SqlGateway,
    SqlStatement, StepLayer, StreamOut,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::engine_loader::{SharedWorkers, assemble_engine};
use crate::commands::live_report::Live;
use crate::commands::node_properties::{PropertyRun, check_properties};
use crate::commands::not_null::NotNullWatch;
use crate::project::{BlokProjectConfig, cli_io, load_project_units, load_queries};

const SCOPE: &str = "cli.test";

/// Workers that know they run tests (`BLOK_MODE=test`): a block's dev fallback, such as the mail
/// outbox, writes nothing to the project (BLOK-199).
pub(crate) fn test_workers() -> SharedWorkers {
    SharedWorkers {
        mode: Some("test"),
        ..SharedWorkers::default()
    }
}

/// The connections a test lends its node: handle -> fields.
type Connections = BTreeMap<String, BTreeMap<String, String>>;

/// One `setup` statement; with `on`, only a bench on that database runs it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupStatement {
    #[serde(flatten)]
    pub statement: SqlStatement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<SetupDatabase>,
}

/// The databases a bench runs on: `SQLite`, or Postgres with `--db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SetupDatabase {
    Sqlite,
    Postgres,
}

/// One `<name>.test.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeTestFile {
    /// The node under test; defaults to the contract beside the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Fake connections, by the handle the contract's `connections` names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: Connections,
    /// Statements run once on the file's fresh database, after the migrations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStatement>,
    #[serde(default)]
    pub cases: Vec<NodeTestCase>,
    /// The schema `blokctl test --properties` generates inputs from, narrower than the contract's
    /// `input` (realistic amounts, a few payees), so most calls reach an output (ADR 0040).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate: Option<blok_domain::JsonSchema>,
    /// Makes the generated lines of a list add up to zero per group (a posting's entries per
    /// currency), so a double-entry node's properties are checked on postings (ADR 0040).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<blok_domain::Balance>,
    /// The instant every call takes as now (`ctx.now`, the standard library's clock), an RFC 3339
    /// time: a node that reads the time (a TOTP code, an expiry) gets the same answer every run,
    /// and `--properties` checks it at that instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    /// Answers of a fake HTTP service the bench serves on a loopback port for this file; every
    /// `{{http}}` in the file is its base URL (`node_test_http`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<crate::commands::node_test_http::FakeResponse>,
    /// The base URL of that service, once it runs.
    #[serde(skip)]
    pub(crate) fake_base: Option<String>,
}

/// One case: the input, and what the node must answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeTestCase {
    pub name: String,
    #[serde(default)]
    pub input: Value,
    /// Replaces the file's connection of the same handle for this case.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: Connections,
    /// The `ctx.cursor` a stream's source starts from (ADR 0061); null when absent.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub cursor: Value,
    /// Statements run just before this case, after the cases above it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStatement>,
    /// Replaces the file's `now` for this case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    #[serde(default)]
    pub expect: Expectation,
}

/// What a case expects: an output (matched as a subset) or a declared error code, and the rows
/// queries read afterwards.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expectation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sql: Vec<SqlCheck>,
    /// What a stream's source handed to `ctx.deliver`, in order, each matched as a subset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered: Option<Vec<Value>>,
    /// The pieces the node handed `ctx.write`, in order, each matched as a subset. A case with it
    /// has a caller that listens; any other has none, and `ctx.write` is not there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<Vec<Value>>,
}

/// A query run after the case, and the rows it must return (each row matched as a subset).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlCheck {
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
    pub rows: Vec<Value>,
}

/// Keeps what a stream's source delivers in a test.
#[derive(Debug, Default)]
struct TestInbox(std::sync::Mutex<Vec<Value>>);

impl TestInbox {
    fn take(&self) -> Value {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Value::Array(std::mem::take(&mut *held))
    }
}

#[async_trait]
impl MessageSink for TestInbox {
    async fn deliver(
        &self,
        messages: &[SourceMessage],
        _: Option<&Value>,
    ) -> Result<u64, BlokError> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend(messages.iter().map(|m| json!(m)));
        Ok(messages.len() as u64)
    }
}

/// Everything a node writes while it works.
async fn all_pieces(pieces: Option<&mut Pieces>) -> Value {
    let mut written = Vec::new();
    if let Some(pieces) = pieces {
        while let Some(piece) = pieces.next().await {
            written.push(piece);
        }
    }
    Value::Array(written)
}

/// The result of one case.
#[derive(Debug, Clone, Serialize)]
pub struct CaseReport {
    pub name: String,
    pub ok: bool,
    pub ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The seed a property check ran with (`--properties`), so it can be repeated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// The smallest input that breaks a property, after shrinking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<Value>,
}

/// The result of one test file.
#[derive(Debug, Clone, Serialize)]
pub struct FileReport {
    pub path: String,
    pub node: String,
    pub cases: Vec<CaseReport>,
}

/// The result of `blokctl test`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TestReport {
    pub passed: usize,
    pub failed: usize,
    /// Nodes in `nodes/` without a test file.
    pub untested: Vec<String>,
    /// With `--properties`: nodes in `nodes/` that change something (an effect that does
    /// more than read) but declare no property.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_properties: Vec<String>,
    pub files: Vec<FileReport>,
}

/// The test file that belongs beside a contract: `<name>.contract.json` -> `<name>.test.json`
/// (`contract.json` -> `test.json` in a package folder).
#[must_use]
pub fn test_path_for(contract_path: &Path) -> Option<PathBuf> {
    let name = contract_path.file_name()?.to_str()?;
    let stem = name.strip_suffix("contract.json")?;
    Some(contract_path.with_file_name(format!("{stem}test.json")))
}

/// `blokctl test [filter...] [--json] [--properties]`: runs every node test whose node id or
/// path contains one of `filters` (all when none), and with `properties` also checks every
/// contract property against generated inputs (ADR 0040). Fails with `node_tests_failed`,
/// carrying the report, when any case fails.
pub async fn cmd_test(
    project_dir: &Path,
    filters: &[String],
    as_json: bool,
    properties: Option<PropertyRun>,
    database: Option<&str>,
) -> Result<String, BlokError> {
    let extras = TestExtras::default();
    cmd_test_with(project_dir, filters, as_json, properties, database, &extras).await
}

/// What `blokctl test` adds to the node tests: the workflows' HTTP tests, and a `JUnit` report.
#[derive(Debug, Clone, Default)]
pub struct TestExtras {
    /// Also run every workflow's `<name>.test.json` through the app's router.
    pub workflows: bool,
    /// Write the report as `JUnit` XML here (CI), passed or not.
    pub junit: Option<PathBuf>,
    /// Tell each result as it comes (`--live`).
    pub live: Live,
}

impl TestExtras {
    /// The workflow tests too, reported to `junit` when set.
    pub const fn workflows(junit: Option<PathBuf>) -> Self {
        Self {
            workflows: true,
            junit,
            live: Live::new(false),
        }
    }

    #[must_use]
    pub const fn live(mut self, live: Live) -> Self {
        self.live = live;
        self
    }
}

/// [`cmd_test`] with the workflow tests and the `JUnit` report of [`TestExtras`].
pub async fn cmd_test_with(
    project_dir: &Path,
    filters: &[String],
    as_json: bool,
    properties: Option<PropertyRun>,
    database: Option<&str>,
    extras: &TestExtras,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let loaded = load_project_units(project_dir)?;
    let mut report = TestReport::default();
    let mut targets = Vec::new();
    for (id, contract_path) in &loaded.contract_paths {
        let in_nodes = contract_path.starts_with(project_dir.join("nodes"));
        let test_path = test_path_for(contract_path).filter(|p| p.is_file());
        let contract = loaded.contracts.get(id);
        let has_properties = contract.is_some_and(|c| !c.properties.is_empty());
        if test_path.is_none() && in_nodes {
            report.untested.push(id.clone());
        }
        if properties.is_some()
            && in_nodes
            && !has_properties
            && contract.is_some_and(NodeContract::leaves_a_change)
        {
            report.without_properties.push(id.clone());
        }
        let shown = test_path.as_ref().map_or_else(
            || display_path(project_dir, contract_path),
            |p| display_path(project_dir, p),
        );
        let wanted = test_path.is_some() || (properties.is_some() && has_properties);
        if wanted
            && (filters.is_empty() || filters.iter().any(|f| id.contains(f) || shown.contains(f)))
        {
            targets.push((id.clone(), test_path, shown));
        }
    }
    let workers = test_workers();
    let site = BenchSite {
        dir: project_dir,
        project: &project,
        workers: &workers,
        database,
        live: extras.live,
        secrets: None,
    };
    if extras.live.is_on() {
        let total = cases_ahead(
            &site,
            &loaded,
            filters,
            &targets,
            properties.is_some(),
            extras.workflows,
        );
        extras.live.tell("start", json!({ "total": total }));
    }
    run_node_files(&site, &loaded, targets, properties, &mut report).await?;
    if extras.workflows {
        run_workflow_files(&site, &loaded, filters, &mut report).await?;
    }
    if let Some(path) = &extras.junit {
        crate::commands::junit::write(path, &report)?;
    }
    crate::commands::test_record::write(project_dir, &loaded, &report);
    finish(&report, as_json)
}

/// How many results the run will tell, for its progress. A file that does not read counts none:
/// the run says why when it comes to it.
fn cases_ahead(
    site: &BenchSite<'_>,
    loaded: &crate::project::LoadedProject,
    filters: &[String],
    targets: &[(String, Option<PathBuf>, String)],
    properties: bool,
    workflows: bool,
) -> usize {
    use crate::commands::workflow_test::{read_workflow_test, workflow_tests};
    let nodes = targets.iter().map(|(id, path, _)| {
        let file = path.as_deref().and_then(|path| read_test_file(path).ok());
        let contract = loaded.contracts.get(id).filter(|_| properties);
        file.map_or(0, |file| file.cases.len()) + contract.map_or(0, |c| c.properties.len())
    });
    let routes = workflow_tests(loaded).into_iter().filter(|(id, path)| {
        let shown = display_path(site.dir, path);
        workflows
            && (filters.is_empty() || filters.iter().any(|f| id.contains(f) || shown.contains(f)))
    });
    let routes = routes.filter_map(|(_, path)| read_workflow_test(&path).ok());
    nodes.sum::<usize>() + routes.map(|file| file.cases.len()).sum::<usize>()
}

/// Runs each node's test file (and, with `properties`, its property checks).
async fn run_node_files(
    site: &BenchSite<'_>,
    loaded: &crate::project::LoadedProject,
    targets: Vec<(String, Option<PathBuf>, String)>,
    properties: Option<PropertyRun>,
    report: &mut TestReport,
) -> Result<(), BlokError> {
    for (id, test_path, shown) in targets {
        let file = match &test_path {
            Some(path) => read_test_file(path)?,
            None => NodeTestFile::default(),
        };
        site.live.tell("file", json!({ "node": id, "path": shown }));
        // Lives until the file's cases and properties are done.
        let (file, _fake_http) = crate::commands::node_test_http::with_fake_http(file).await?;
        let mut file_report = if test_path.is_some() {
            let migrate = loaded.contracts.get(&id).is_none_or(touches_database)
                || !file.setup.is_empty()
                || file.cases.iter().any(|case| !case.setup.is_empty());
            run_test_file(site, &id, &file, shown, migrate).await
        } else {
            FileReport {
                path: shown,
                node: id.clone(),
                cases: Vec::new(),
            }
        };
        if let (Some(run), Some(contract)) = (properties, loaded.contracts.get(&id))
            && !contract.properties.is_empty()
        {
            let checked = run_properties(site, contract, &file, run);
            let checked = checked.await;
            for case in &checked {
                site.tell_case(&id, &file_report.path, case);
            }
            file_report.cases.extend(checked);
        }
        report.add(file_report);
    }
    Ok(())
}

/// Each workflow's HTTP test file whose workflow id or path matches a filter (all when none).
async fn run_workflow_files(
    site: &BenchSite<'_>,
    loaded: &crate::project::LoadedProject,
    filters: &[String],
    report: &mut TestReport,
) -> Result<(), BlokError> {
    use crate::commands::workflow_test::{read_workflow_test, run_workflow_test, workflow_tests};
    for (id, path) in workflow_tests(loaded) {
        let shown = display_path(site.dir, &path);
        if !(filters.is_empty() || filters.iter().any(|f| id.contains(f) || shown.contains(f))) {
            continue;
        }
        site.live.tell("file", json!({ "node": id, "path": shown }));
        // Lives until the file's cases are done.
        let (file, _fake_http) =
            crate::commands::node_test_http::with_fake_http(read_workflow_test(&path)?).await?;
        report.add(run_workflow_test(site, &id, &file, shown).await);
    }
    Ok(())
}

/// Checks a contract's properties on a bench of their own (the test file's connections and
/// setup, a fresh database), so the cases above never leave rows behind for them.
/// Whether a node reads or writes the project database, so its bench needs the migrations: one
/// that never does runs even where the migrations are written for Postgres only.
fn touches_database(contract: &NodeContract) -> bool {
    contract
        .effects
        .iter()
        .any(|effect| ["db", DB_READ, DB_TOUCH].contains(&effect.as_str()))
}

async fn run_properties(
    site: &BenchSite<'_>,
    contract: &NodeContract,
    file: &NodeTestFile,
    run: PropertyRun,
) -> Vec<CaseReport> {
    let started = Instant::now();
    match TestBench::start(site, file, touches_database(contract)).await {
        Ok(bench) => {
            let reports = check_properties(&bench, contract, file, run).await;
            bench.close().await;
            reports
        }
        Err(err) => vec![failed_start(
            started,
            format!("[{}] {}", err.code, err.message),
        )],
    }
}

/// `blokctl test --builtin [filter...] [--json]`: runs the cases the standard library nodes carry
/// (`blok_engine::system_node_tests()`), each on a fresh engine and database in a scratch project,
/// so it needs no project of its own.
pub async fn cmd_test_builtin(filters: &[String], as_json: bool) -> Result<String, BlokError> {
    let scratch = std::env::temp_dir().join(format!("blok-test-builtin-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).map_err(|e| cli_io("create scratch project", &e))?;
    std::fs::write(
        scratch.join("blok.json"),
        r#"{ "name": "builtin-tests", "version": "0.0.0" }"#,
    )
    .map_err(|e| cli_io("write scratch blok.json", &e))?;
    let outcome = run_builtin_files(&scratch, filters).await;
    let _ = std::fs::remove_dir_all(&scratch);
    finish(&outcome?, as_json)
}

async fn run_builtin_files(scratch: &Path, filters: &[String]) -> Result<TestReport, BlokError> {
    let project = BlokProjectConfig::load(scratch)?;
    let workers = test_workers();
    let site = BenchSite {
        dir: scratch,
        project: &project,
        workers: &workers,
        database: None,
        live: Live::default(),
        secrets: None,
    };
    let mut report = TestReport::default();
    for (name, raw) in blok_engine::system_node_tests() {
        let shown = format!("builtin:{name}");
        let file = parse_test_file(raw, &shown)?;
        let Some(node) = file.node.clone() else {
            continue;
        };
        if filters.is_empty() || filters.iter().any(|f| node.contains(f) || name.contains(f)) {
            let file_report = run_test_file(&site, &node, &file, shown, true).await;
            report.add(file_report);
        }
    }
    Ok(report)
}

/// Reads and parses one test file.
pub fn read_test_file(path: &Path) -> Result<NodeTestFile, BlokError> {
    let raw = std::fs::read_to_string(path).map_err(|e| cli_io("read test file", &e))?;
    parse_test_file(&raw, &path.display().to_string())
}

/// Parses test file text; `origin` names it in errors.
pub fn parse_test_file(raw: &str, origin: &str) -> Result<NodeTestFile, BlokError> {
    let invalid = |why: String| {
        BlokError::new(
            "invalid_node_test",
            format!("Invalid node test {origin}: {why}"),
            SCOPE,
            ErrorCategory::Validation,
        )
    };
    let file: NodeTestFile = serde_json::from_str(raw).map_err(|e| invalid(e.to_string()))?;
    let times = std::iter::once(&file.now).chain(file.cases.iter().map(|c| &c.now));
    for now in times.flatten() {
        now_ms(now).map_err(invalid)?;
    }
    Ok(file)
}

/// A test file's `now` (RFC 3339) in unix ms.
pub(crate) fn now_ms(text: &str) -> Result<u64, String> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
        .ok_or_else(|| {
            format!(
                "`now` must be an RFC 3339 time after 1970 (2026-01-01T00:00:00Z), not \"{text}\""
            )
        })
}

/// The fixed instant of a call: the case's `now`, else the file's (checked when the file parsed).
pub(crate) fn fixed_now(file: &NodeTestFile, case: Option<&NodeTestCase>) -> Option<u64> {
    case.and_then(|c| c.now.as_deref())
        .or(file.now.as_deref())
        .and_then(|text| now_ms(text).ok())
}

impl TestReport {
    pub(crate) fn add(&mut self, file: FileReport) {
        for case in &file.cases {
            if case.ok {
                self.passed += 1;
            } else {
                self.failed += 1;
            }
        }
        self.files.push(file);
    }

    /// Human-readable lines: one per case, then the totals and the untested nodes.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        // A handler that does not build fails every case with the same page of compiler output.
        let mut shown = BTreeSet::new();
        for file in &self.files {
            let _ = writeln!(out, "{} ({})", file.node, file.path);
            for case in &file.cases {
                let mark = if case.ok { "ok  " } else { "FAIL" };
                let _ = writeln!(out, "  {mark} {} ({} ms)", case.name, case.ms);
                if let Some(message) = &case.message {
                    if message.lines().count() > 3 && !shown.insert(message) {
                        let _ = writeln!(out, "       the same error as above");
                        continue;
                    }
                    for line in message.lines() {
                        let _ = writeln!(out, "       {line}");
                    }
                }
            }
        }
        let _ = writeln!(
            out,
            "\n{} passed, {} failed, {} test files.",
            self.passed,
            self.failed,
            self.files.len()
        );
        if !self.without_properties.is_empty() {
            let _ = writeln!(
                out,
                "{} nodes change state but declare no property: {}",
                self.without_properties.len(),
                self.without_properties.join(", ")
            );
        }
        if !self.untested.is_empty() {
            let _ = writeln!(
                out,
                "{} nodes have no <name>.test.json: {}",
                self.untested.len(),
                self.untested.join(", ")
            );
        }
        out
    }
}

fn finish(report: &TestReport, as_json: bool) -> Result<String, BlokError> {
    let text = if as_json {
        serde_json::to_string_pretty(&report)
            .map(|s| format!("{s}\n"))
            .map_err(|e| BlokError::unexpected(e.to_string(), SCOPE))?
    } else {
        report.render()
    };
    if report.failed == 0 {
        return Ok(text);
    }
    Err(BlokError::new(
        "node_tests_failed",
        format!(
            "{} of {} test cases failed.\n{text}",
            report.failed,
            report.passed + report.failed
        ),
        SCOPE,
        ErrorCategory::Validation,
    )
    .with_details(json!(report)))
}

fn display_path(project_dir: &Path, path: &Path) -> String {
    path.strip_prefix(project_dir)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Runs one file on a fresh engine and database; a file that cannot start fails as one case.
pub(crate) async fn run_test_file(
    site: &BenchSite<'_>,
    contract_id: &str,
    file: &NodeTestFile,
    path: String,
    migrate: bool,
) -> FileReport {
    let node = file.node.clone().unwrap_or_else(|| contract_id.to_owned());
    let started = Instant::now();
    let cases = match TestBench::start(site, file, migrate).await {
        Ok(bench) if node == contract_id => {
            let mut cases = Vec::new();
            for (index, case) in file.cases.iter().enumerate() {
                let report = bench.run_case(&node, file, index, case).await;
                site.tell_case(&node, &path, &report);
                cases.push(report);
            }
            bench.close().await;
            cases
        }
        Ok(bench) => {
            bench.close().await;
            site.not_started(
                &node,
                &path,
                failed_start(
                    started,
                    format!("the file names {node}, but the contract beside it is {contract_id}"),
                ),
            )
        }
        Err(err) => site.not_started(
            &node,
            &path,
            failed_start(started, format!("[{}] {}", err.code, err.message)),
        ),
    };
    FileReport { path, node, cases }
}

fn failed_start(started: Instant, message: String) -> CaseReport {
    CaseReport {
        name: "(setup)".to_owned(),
        ok: false,
        ms: started.elapsed().as_millis(),
        message: Some(message),
        seed: None,
        counterexample: None,
    }
}

/// Where test benches run: the project, its shared workers and, with `--db`, the Postgres
/// server each bench gets a fresh database on (else each gets a fresh SQLite file).
pub(crate) struct BenchSite<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) project: &'a BlokProjectConfig,
    pub(crate) workers: &'a SharedWorkers,
    pub(crate) database: Option<&'a str>,
    pub(crate) live: Live,
    /// The connections to lend in place of the file's made-up ones (`blokctl eval`).
    pub(crate) secrets: Option<Arc<dyn SecretStore>>,
}

impl BenchSite<'_> {
    pub(crate) fn tell_case(&self, node: &str, path: &str, case: &CaseReport) {
        let facts = json!({ "node": node, "path": path, "case": case });
        self.live.tell("case", facts);
    }

    /// The one result of a file that could not start.
    pub(crate) fn not_started(&self, node: &str, path: &str, why: CaseReport) -> Vec<CaseReport> {
        self.tell_case(node, path, &why);
        vec![why]
    }
}

/// A bench's own database: a SQLite file, or a scratch Postgres database.
enum BenchDb {
    Sqlite(PathBuf),
    Postgres(ScratchDatabase),
}

/// One file's engine and its throwaway database.
pub(crate) struct TestBench {
    engine: Arc<blok_engine::Engine>,
    /// The project's workflows and their shapes, which an HTTP bench serves.
    pub(crate) workflows: Vec<(String, blok_domain::Workflow)>,
    pub(crate) shapes: BTreeMap<String, blok_domain::WorkflowShape>,
    database: Arc<SqlStore>,
    db: BenchDb,
    polyglot: Option<Arc<blok_triggers::PolyglotWorkers>>,
    not_null: Arc<NotNullWatch>,
}

/// What a bench adds to its engine, given the bench's database.
pub(crate) type Configure<'a> = dyn Fn(EngineBuilder, &Arc<SqlStore>) -> EngineBuilder + Sync + 'a;

static NEXT_DB: AtomicU64 = AtomicU64::new(0);

impl TestBench {
    pub(crate) async fn start(
        site: &BenchSite<'_>,
        file: &NodeTestFile,
        migrate: bool,
    ) -> Result<Self, BlokError> {
        Self::start_with(site, file, migrate, &|builder, _| builder).await
    }

    /// [`Self::start`] with more on the engine (a journal, the fault kit's layers).
    pub(crate) async fn start_with(
        site: &BenchSite<'_>,
        file: &NodeTestFile,
        migrate: bool,
        configure: &Configure<'_>,
    ) -> Result<Self, BlokError> {
        let (db, dsn) = Self::fresh_database(site.database).await?;
        let database = match SqlStore::connect(&dsn).await {
            Ok(store) => Arc::new(store),
            Err(err) => {
                discard(db).await;
                return Err(err);
            }
        };
        // A query that does not read fails the bench below, with its file.
        let not_null = NotNullWatch::new(&load_queries(site.dir).unwrap_or_default());
        let watched = |builder: EngineBuilder, database: &Arc<SqlStore>| {
            configure(builder, database).layer(Arc::clone(&not_null) as Arc<dyn StepLayer>)
        };
        let bench = Self::assemble(site, file, migrate, &database, &watched).await;
        match bench {
            Ok(assembled) => Ok(Self {
                engine: Arc::new(assembled.engine),
                workflows: assembled.workflows,
                shapes: assembled.shapes,
                database,
                db,
                polyglot: assembled.polyglot,
                not_null,
            }),
            Err(err) => {
                drop(database);
                discard(db).await;
                Err(err)
            }
        }
    }

    async fn fresh_database(server: Option<&str>) -> Result<(BenchDb, String), BlokError> {
        let name = format!(
            "blok_test_{}_{}",
            std::process::id(),
            NEXT_DB.fetch_add(1, Ordering::Relaxed)
        );
        if let Some(server) = server {
            let scratch = ScratchDatabase::create(server, &name).await?;
            let url = scratch.url().to_owned();
            return Ok((BenchDb::Postgres(scratch), url));
        }
        let db_path = std::env::temp_dir().join(format!("{name}.sqlite"));
        let _ = std::fs::remove_file(&db_path);
        let dsn = format!("sqlite://{}?mode=rwc&attach=none", db_path.display());
        Ok((BenchDb::Sqlite(db_path), dsn))
    }

    async fn assemble(
        site: &BenchSite<'_>,
        file: &NodeTestFile,
        migrate: bool,
        database: &Arc<SqlStore>,
        configure: &Configure<'_>,
    ) -> Result<crate::commands::engine_loader::AssembledProjectEngine, BlokError> {
        if migrate {
            crate::commands::migrate::apply(database, site.dir).await?;
        }
        run_setup(database.as_ref(), &file.setup).await?;
        let kv = blok_store_sql::SqlKv::new(Arc::clone(database), None, 0);
        // The journal is what gives the app's workflows `run/signal@1` and its like (BLOK-465).
        let builder = configure(
            EngineBuilder::new()
                .journal(Arc::clone(database) as Arc<dyn RunJournal>)
                .sql(Arc::clone(database) as Arc<dyn SqlGateway>)
                .kv(Arc::new(kv)),
            database,
        );
        assemble_engine(
            site.dir,
            site.project,
            builder,
            match &site.secrets {
                Some(own) => Arc::clone(own),
                None => Arc::new(test_secrets(file)),
            },
            site.workers,
            crate::commands::contained::outbound(file)?,
        )
        .await
    }

    async fn run_case(
        &self,
        node: &str,
        file: &NodeTestFile,
        index: usize,
        case: &NodeTestCase,
    ) -> CaseReport {
        let started = Instant::now();
        let outcome = self.case_outcome(node, file, index, case).await;
        let message = self.judge(outcome).err();
        CaseReport {
            name: case.name.clone(),
            ok: message.is_none(),
            ms: started.elapsed().as_millis(),
            message,
            seed: None,
            counterexample: None,
        }
    }

    async fn case_outcome(
        &self,
        node: &str,
        file: &NodeTestFile,
        index: usize,
        case: &NodeTestCase,
    ) -> Result<(), String> {
        run_setup(self.database.as_ref(), &case.setup)
            .await
            .map_err(|e| format!("setup failed: [{}] {}", e.code, e.message))?;
        let inbox = Arc::new(TestInbox::default());
        let (stream, mut pieces) = case.expect.written.is_some().then(StreamOut::new).unzip();
        let options = CallOptions {
            stream,
            connect: case_bindings(file, index, case),
            now_ms: fixed_now(file, Some(case)),
            source: Some(Arc::new(SourceFeed {
                sink: Arc::clone(&inbox) as Arc<dyn MessageSink>,
                cursor: case.cursor.clone(),
            })),
            as_step: true,
            ..CallOptions::default()
        };
        let call = self
            .engine
            .call_with_options(node, case.input.clone(), options);
        let (answer, written) = tokio::join!(call, all_pieces(pieces.as_mut()));
        check_answer(&case.expect, answer)?;
        if let Some(want) = &case.expect.written
            && let Some(why) = subset_mismatch(&json!(want), &written, "written")
        {
            return Err(format!("{why}\n  written: {written}"));
        }
        if let Some(want) = &case.expect.delivered {
            let got = inbox.take();
            if let Some(why) = subset_mismatch(&json!(want), &got, "delivered") {
                return Err(format!("{why}\n  delivered: {got}"));
            }
        }
        for check in &case.expect.sql {
            self.check_rows(check).await?;
        }
        Ok(())
    }

    async fn check_rows(&self, check: &SqlCheck) -> Result<(), String> {
        let statement = SqlStatement {
            sql: check.sql.clone(),
            params: check.params.clone(),
            expect: None,
        };
        let results = self.database.read(&[statement]).await.map_err(|e| {
            format!(
                "sql check `{}` failed: [{}] {}",
                check.sql, e.code, e.message
            )
        })?;
        let rows: Vec<Value> = results
            .into_iter()
            .flat_map(|r| r.rows)
            .map(Value::Object)
            .collect();
        subset_mismatch(
            &Value::Array(check.rows.clone()),
            &Value::Array(rows.clone()),
            "rows",
        )
        .map_or(Ok(()), |why| {
            Err(format!(
                "sql check `{}`: {why}\n  got rows: {}",
                check.sql,
                json!(rows)
            ))
        })
    }

    /// A case's outcome, or the declared not-null columns its queries returned null in.
    pub(crate) fn judge(&self, outcome: Result<(), String>) -> Result<(), String> {
        self.not_null.judge(outcome)
    }

    /// Calls a node on this bench's engine.
    pub(crate) async fn call(
        &self,
        node: &str,
        input: Value,
        options: CallOptions,
    ) -> Result<Value, BlokError> {
        self.engine.call_with_options(node, input, options).await
    }

    /// The bench's engine and database, for an HTTP bench around them.
    pub(crate) fn parts(&self) -> (Arc<blok_engine::Engine>, Arc<SqlStore>) {
        (Arc::clone(&self.engine), Arc::clone(&self.database))
    }

    /// The bench's compiled handlers, warm: the next bench on the same project keeps them.
    pub(crate) fn polyglot(&self) -> Option<Arc<blok_triggers::PolyglotWorkers>> {
        self.polyglot.clone()
    }

    /// Runs a case's or a file's setup statements on the bench's database.
    pub(crate) async fn setup(&self, statements: &[SetupStatement]) -> Result<(), BlokError> {
        run_setup(self.database.as_ref(), statements).await
    }

    /// Checks the rows a query reads, as a node case's `expect.sql` does.
    pub(crate) async fn expect_rows(&self, check: &SqlCheck) -> Result<(), String> {
        self.check_rows(check).await
    }

    pub(crate) async fn close(self) {
        drop(self.engine);
        drop(self.database);
        discard(self.db).await;
    }
}

/// Deletes a bench's database: the SQLite file and its journals, or the scratch Postgres
/// database (a database left behind by a crash keeps its `blok_test_` name).
async fn discard(db: BenchDb) {
    match db {
        BenchDb::Sqlite(path) => {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        }
        BenchDb::Postgres(scratch) => {
            let _ = scratch.drop_database().await;
        }
    }
}

/// Every connection the file or a case declares: the file's under its handle, a case's under an
/// alias of its own, so it replaces the file's only for that case.
fn test_secrets(file: &NodeTestFile) -> MemorySecretStore {
    let mut store = MemorySecretStore::new();
    for (handle, fields) in &file.connections {
        store.insert(handle.clone(), fields.clone());
    }
    for (index, case) in file.cases.iter().enumerate() {
        for (handle, fields) in &case.connections {
            store.insert(case_alias(index, handle), fields.clone());
        }
    }
    store
}

fn case_alias(index: usize, handle: &str) -> String {
    format!("case{index}:{handle}")
}

/// The handle -> alias map a case's call binds: its own connections first, then the file's.
fn case_bindings(
    file: &NodeTestFile,
    index: usize,
    case: &NodeTestCase,
) -> BTreeMap<String, String> {
    let mut bindings: BTreeMap<String, String> = file
        .connections
        .keys()
        .map(|handle| (handle.clone(), handle.clone()))
        .collect();
    for handle in case.connections.keys() {
        bindings.insert(handle.clone(), case_alias(index, handle));
    }
    bindings
}

async fn run_setup(database: &SqlStore, statements: &[SetupStatement]) -> Result<(), BlokError> {
    let here = if database.is_postgres() {
        SetupDatabase::Postgres
    } else {
        SetupDatabase::Sqlite
    };
    for setup in statements {
        if setup.on.is_none_or(|on| on == here) {
            database.run(std::slice::from_ref(&setup.statement)).await?;
        }
    }
    Ok(())
}

/// Compares the node's answer with the case's expectation.
fn check_answer(expect: &Expectation, answer: Result<Value, BlokError>) -> Result<(), String> {
    match (answer, &expect.error) {
        (Ok(output), Some(code)) => Err(format!(
            "expected error `{code}`, the node answered: {output}"
        )),
        (Err(err), Some(code)) if &err.code == code => Ok(()),
        (Err(err), Some(code)) => Err(format!(
            "expected error `{code}`, got [{}] {}",
            err.code, err.message
        )),
        (Err(err), None) => Err(format!("the node failed: [{}] {}", err.code, err.message)),
        (Ok(output), None) => match &expect.output {
            Some(want) => subset_mismatch(want, &output, "output")
                .map_or(Ok(()), |why| Err(format!("{why}\n  got: {output}"))),
            None => Ok(()),
        },
    }
}

/// Where `got` differs from `want`, or `None` when it matches: objects in `want` may leave keys
/// out, arrays must have the same length with each item matching, scalars must be equal.
#[must_use]
pub fn subset_mismatch(want: &Value, got: &Value, at: &str) -> Option<String> {
    match (want, got) {
        (Value::Object(want_map), Value::Object(got_map)) => want_map.iter().find_map(|(k, w)| {
            let path = format!("{at}.{k}");
            match got_map.get(k) {
                Some(g) => subset_mismatch(w, g, &path),
                None => Some(format!("{path}: missing (want {w})")),
            }
        }),
        (Value::Array(want_items), Value::Array(got_items)) => {
            if want_items.len() != got_items.len() {
                return Some(format!(
                    "{at}: want {} items, got {}",
                    want_items.len(),
                    got_items.len()
                ));
            }
            want_items
                .iter()
                .zip(got_items)
                .enumerate()
                .find_map(|(i, (w, g))| subset_mismatch(w, g, &format!("{at}[{i}]")))
        }
        _ if numbers_equal(want, got) || want == got => None,
        _ => Some(format!("{at}: want {want}, got {got}")),
    }
}

/// `1` and `1.0` are the same number to a test (languages differ in how they print them).
fn numbers_equal(want: &Value, got: &Value) -> bool {
    match (want.as_f64(), got.as_f64()) {
        (Some(w), Some(g)) => want.is_number() && got.is_number() && (w - g).abs() < f64::EPSILON,
        _ => false,
    }
}

/// The starter test `blokctl new node` writes beside the starter handler, which answers
/// `{ "ok": true, "echo": input }`. Written by hand so `$schema` and `node` come first.
#[must_use]
pub fn starter_test(node_id: &str) -> String {
    let node = Value::String(node_id.to_owned());
    let schema = Value::String(blok_domain::schemas::schema_id_v1("node-test"));
    format!(
        r#"{{
  "$schema": {schema},
  "node": {node},
  "cases": [
    {{
      "name": "answers ok and echoes its input",
      "input": {{ "hello": "blok" }},
      "expect": {{ "output": {{ "ok": true, "echo": {{ "hello": "blok" }} }} }}
    }}
  ]
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_error_is_shown_once() {
        let case = |name: &str, message: &str| CaseReport {
            name: name.into(),
            ok: false,
            ms: 1,
            message: Some(message.into()),
            seed: None,
            counterexample: None,
        };
        let page = "does not build\n1\n2\n3";
        let mut report = TestReport::default();
        report.add(FileReport {
            node: "a@1".into(),
            path: "a.test.json".into(),
            cases: vec![
                case("x", page),
                case("y", page),
                case("z", "short"),
                case("w", "short"),
            ],
        });
        let text = report.render();
        assert_eq!(text.matches("does not build").count(), 1, "{text}");
        assert_eq!(text.matches("the same error as above").count(), 1, "{text}");
        assert_eq!(text.matches("short").count(), 2, "{text}");
    }

    #[test]
    fn output_matches_as_a_subset() {
        let want = json!({ "ok": true, "items": [{ "id": 1 }] });
        let got = json!({ "ok": true, "extra": 3, "items": [{ "id": 1.0, "name": "a" }] });
        assert_eq!(subset_mismatch(&want, &got, "output"), None);
        let missing = subset_mismatch(&json!({ "id": "x" }), &json!({}), "output");
        assert_eq!(missing.as_deref(), Some("output.id: missing (want \"x\")"));
        let short = subset_mismatch(&json!([1, 2]), &json!([1]), "output");
        assert_eq!(short.as_deref(), Some("output: want 2 items, got 1"));
    }

    #[test]
    fn an_expected_error_must_be_the_declared_code() {
        let expect = Expectation {
            error: Some("not_found".into()),
            ..Expectation::default()
        };
        let err = BlokError::new("not_found", "gone", "x@1", ErrorCategory::NotFound);
        assert!(check_answer(&expect, Err(err)).is_ok());
        assert!(check_answer(&expect, Ok(json!({ "ok": true }))).is_err());
        let other = BlokError::new("boom", "gone", "x@1", ErrorCategory::NotFound);
        assert!(check_answer(&expect, Err(other)).is_err());
    }

    #[test]
    fn the_test_file_sits_beside_its_contract() {
        let path = Path::new("nodes/v1/charge/charge.contract.json");
        assert_eq!(
            test_path_for(path),
            Some(PathBuf::from("nodes/v1/charge/charge.test.json"))
        );
        assert_eq!(
            test_path_for(Path::new(".blok/packages/x/contract.json")),
            Some(PathBuf::from(".blok/packages/x/test.json"))
        );
    }

    #[test]
    fn the_starter_test_parses_and_names_its_node() {
        let file = parse_test_file(&starter_test("shop/charge@1"), "starter");
        assert!(
            file.is_ok_and(|f| f.node.as_deref() == Some("shop/charge@1") && f.cases.len() == 1)
        );
    }

    #[test]
    fn unknown_keys_in_a_test_file_are_refused() {
        let err = parse_test_file(r#"{ "cases": [], "casez": [] }"#, "t.json");
        assert!(err.is_err_and(|e| e.code == "invalid_node_test"));
    }
}
