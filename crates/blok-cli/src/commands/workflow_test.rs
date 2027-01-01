//! Workflow tests over HTTP (`<name>.test.json` beside a workflow): each case sends a request
//! through the app's own router (auth, body schema, idempotency, status map, cookies) on a fresh
//! database with the test's connections, and checks the status, headers, body and rows.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use base64::Engine as _;
use blok_domain::{BlokError, HttpFrames, HttpTrigger, Workflow};
use blok_engine::{CallOptions, EngineBuilder, KeepValues, RunJournal, TraceStore};
use blok_http::{join_frames, split_frames};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::commands::dev::{DevBearerAuthenticator, with_inertia, with_limits};
use crate::commands::node_test::{
    BenchSite, CaseReport, FileReport, NodeTestFile, SetupStatement, SqlCheck, TestBench,
    subset_mismatch,
};
use crate::project::{BlokProjectConfig, LoadedProject, cli_io};

/// One workflow's `<name>.test.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTestFile {
    #[serde(default, rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The workflow under test; defaults to the one in the file beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Fake connections, by handle, for every node the route runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, BTreeMap<String, String>>,
    /// Statements run once on the file's fresh database, after the migrations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStatement>,
    /// Answers of a fake HTTP service on a loopback port, running while the file does; every
    /// `{{http}}` in the file is its base URL (`node_test_http`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<crate::commands::node_test_http::FakeResponse>,
    /// The base URL of that service, once it runs.
    #[serde(skip)]
    pub(crate) fake_base: Option<String>,
    #[serde(default)]
    pub cases: Vec<WorkflowTestCase>,
}

/// One request and what the app must answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTestCase {
    pub name: String,
    #[serde(default)]
    pub request: TestRequest,
    /// Statements run just before this case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStatement>,
    #[serde(default)]
    pub expect: HttpExpectation,
}

/// The request a case sends. The method and path default to the route's own (a path with
/// `:params` must be given).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub query: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Sent as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// Sent as NDJSON, one value per line, to a route with `lines`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<Value>>,
    /// Sent as messages in base64, each with its length in front, to a route with `frames`; the
    /// answer's messages are then the `body`, in base64 too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<Vec<String>>,
    /// Sent as these exact bytes, for a body that is not JSON; set its `content-type` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_base64: Option<String>,
    /// Signs in as this subject (the `dev:<subject>` token `blokctl dev` takes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
}

/// What a case expects: the status, headers (exact values, names in any case), the body as a
/// subset (or the exact text when the answer is not JSON), and rows read afterwards.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpExpectation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sql: Vec<SqlCheck>,
}

/// The test file beside a workflow file: `orders.json` (or `.ts`, `.rs`) -> `orders.test.json`.
#[must_use]
pub fn workflow_test_path(workflow_path: &Path) -> Option<PathBuf> {
    let stem = workflow_path.file_stem()?.to_str()?;
    Some(workflow_path.with_file_name(format!("{stem}.test.json")))
}

/// Every workflow with a test file, as `(workflow id, test path)`.
pub(crate) fn workflow_tests(loaded: &LoadedProject) -> Vec<(String, PathBuf)> {
    loaded
        .workflow_paths
        .iter()
        .filter_map(|(id, path)| {
            let test = workflow_test_path(path).filter(|p| p.is_file())?;
            Some((id.clone(), test))
        })
        .collect()
}

pub(crate) fn read_workflow_test(path: &Path) -> Result<WorkflowTestFile, BlokError> {
    let raw = std::fs::read_to_string(path).map_err(|e| cli_io("read workflow test", &e))?;
    serde_json::from_str(&raw).map_err(|e| {
        BlokError::invalid_input(
            format!("Invalid workflow test {}: {e}", path.display()),
            "cli.test",
        )
    })
}

/// Runs one workflow test file on a fresh bench behind the app's router.
pub(crate) async fn run_workflow_test(
    site: &BenchSite<'_>,
    workflow_id: &str,
    file: &WorkflowTestFile,
    path: String,
) -> FileReport {
    let id = file
        .workflow
        .clone()
        .unwrap_or_else(|| workflow_id.to_owned());
    let started = Instant::now();
    let bench_file = NodeTestFile {
        connections: file.connections.clone(),
        setup: file.setup.clone(),
        fake_base: file.fake_base.clone(),
        ..NodeTestFile::default()
    };
    // Runs are journaled in the app's database, as `serve` keeps them: a step that fails rolls
    // back its writes (ADR 0027 §4), which a route test must see (BLOK-236).
    let journaled = |builder: EngineBuilder, database: &Arc<SqlStore>| {
        builder.journal(Arc::clone(database) as Arc<dyn RunJournal>)
    };
    let cases = match TestBench::start_with(site, &bench_file, true, &journaled).await {
        Ok(bench) => {
            let ready = route_of(&bench.workflows, workflow_id, file)
                .map(|http| http.map(Route::of))
                .map_err(|problem| BlokError::invalid_input(problem, "cli.test"))
                .and_then(|route| Ok((app_router(site.dir, &bench, false)?, route)));
            let cases = match ready {
                Ok((router, Some(route))) => {
                    let told = |case: &CaseReport| site.tell_case(&id, &path, case);
                    run_cases(&bench, &router, &route, file, &told).await
                }
                Ok((_, None)) => Vec::new(),
                Err(err) => site.not_started(&id, &path, failed(started, &err)),
            };
            bench.close().await;
            cases
        }
        Err(err) => site.not_started(&id, &path, failed(started, &err)),
    };
    FileReport {
        path,
        node: id,
        cases,
    }
}

async fn run_cases(
    bench: &TestBench,
    router: &Router,
    route: &Route,
    file: &WorkflowTestFile,
    told: &(dyn Fn(&CaseReport) + Sync),
) -> Vec<CaseReport> {
    let mut reports = Vec::new();
    for case in &file.cases {
        let started = Instant::now();
        let outcome = run_case(bench, router, route, case).await;
        let message = bench.judge(outcome).err();
        let report = CaseReport {
            name: case.name.clone(),
            ok: message.is_none(),
            ms: started.elapsed().as_millis(),
            message,
            seed: None,
            counterexample: None,
        };
        told(&report);
        reports.push(report);
    }
    reports
}

fn failed(started: Instant, err: &BlokError) -> CaseReport {
    CaseReport {
        name: "(setup)".to_owned(),
        ok: false,
        ms: started.elapsed().as_millis(),
        message: Some(format!("[{}] {}", err.code, err.message)),
        seed: None,
        counterexample: None,
    }
}

/// The route of the workflow under test.
struct Route {
    method: String,
    path: String,
    /// What a request with `"frames"` is made of.
    frames: Option<HttpFrames>,
}

impl Route {
    fn of(http: &HttpTrigger) -> Self {
        Self {
            method: format!("{:?}", http.method).to_ascii_uppercase(),
            path: http.path.clone(),
            frames: http.frames.clone(),
        }
    }
}

/// The `http` trigger the test file beside the workflow `beside` sends its requests to, or what is
/// wrong with the file (BLOK-505). None for a file with no cases beside a workflow with no route:
/// it only lends its connections and setup to `blokctl test --faults`.
fn route_of<'a>(
    workflows: &'a [(String, Workflow)],
    beside: &str,
    file: &WorkflowTestFile,
) -> Result<Option<&'a HttpTrigger>, String> {
    let named = file.workflow.as_deref();
    let id = named.unwrap_or(beside);
    let Some((_, workflow)) = workflows.iter().find(|(known, _)| known == id) else {
        return Err(format!(
            "\"workflow\": \"{id}\" is no workflow of this project. The one beside this file is \"{beside}\", which it tests with no \"workflow\" key"
        ));
    };
    let http = workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
    if http.is_some() || file.cases.is_empty() {
        return Ok(http);
    }
    Err(format!(
        "{id} has no http trigger, and the cases of a workflow's test are requests. `blokctl test --faults {id}` runs it without one"
    ))
}

/// The test files of workflows that `blokctl test` cannot run, for `blokctl check`.
pub(crate) fn test_file_problems(project_dir: &Path, loaded: &LoadedProject) -> Vec<String> {
    let mut found = Vec::new();
    for (id, path) in workflow_tests(loaded) {
        let shown = path.strip_prefix(project_dir).unwrap_or(&path).display();
        let problem = match read_workflow_test(&path) {
            Ok(file) => route_of(&loaded.workflows, &id, &file).err(),
            Err(err) => {
                found.push(err.message);
                None
            }
        };
        found.extend(problem.map(|problem| format!("{shown}: {problem}")));
    }
    found
}

/// The app's router around the bench's engine, with dev tokens; `studio` also serves the runs the
/// bench's database keeps.
fn app_router(project_dir: &Path, bench: &TestBench, studio: bool) -> Result<Router, BlokError> {
    let (engine, database) = bench.parts();
    let memory = Arc::new(MemoryStore::new());
    let journal: Arc<dyn RunJournal> = if studio {
        Arc::clone(&database) as _
    } else {
        Arc::clone(&memory) as _
    };
    let traces: Arc<dyn TraceStore> = if studio {
        Arc::clone(&database) as _
    } else {
        memory
    };
    let config = ServerConfig {
        enable_studio: studio,
        enable_realtime: false,
        enforce_runtime_readiness: false,
        plain_http_cookies: true,
        ..ServerConfig::default()
    };
    let builder = BlokServerBuilder::new(engine, bench.workflows.clone(), bench.shapes.clone())
        .config(config)
        .authenticator(Arc::new(DevBearerAuthenticator::new()))
        .journal(journal)
        .trace_store(traces)
        .http_idempotency(database as Arc<dyn blok_http::IdempotencyKeys>);
    let builder = with_inertia(builder, project_dir, &bench.workflows, None)?;
    let builder = with_limits(builder, &BlokProjectConfig::load(project_dir)?)?;
    let server = builder.build()?;
    // A live route answers with what is there now: nothing speaks on its channels during a case.
    server.realtime_hub().close();
    Ok(server.into_router())
}

/// What the app answered to a request.
struct Answered {
    status: u16,
    headers: Vec<(String, String)>,
    bytes: Vec<u8>,
}

async fn send(router: &Router, request: Request<Body>) -> Result<Answered, String> {
    let answer = router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| format!("the router failed: {e}"))?;
    let status = answer.status().as_u16();
    let headers = answer
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let bytes = axum::body::to_bytes(answer.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| format!("reading the answer failed: {e}"))?
        .to_vec();
    Ok(Answered {
        status,
        headers,
        bytes,
    })
}

/// Runs a workflow once on a fresh bench (`blokctl mcp`'s `run_workflow`) and says what came of it:
/// the answer of its route, or its output when it has none, and the run with every step.
pub(crate) async fn answer_once(
    site: &BenchSite<'_>,
    workflow_id: &str,
    file: &WorkflowTestFile,
    request: &TestRequest,
) -> Result<Value, BlokError> {
    let bench_file = NodeTestFile {
        connections: file.connections.clone(),
        setup: file.setup.clone(),
        fake_base: file.fake_base.clone(),
        ..NodeTestFile::default()
    };
    let watched = |builder: EngineBuilder, database: &Arc<SqlStore>| {
        builder
            .journal(Arc::clone(database) as Arc<dyn RunJournal>)
            .trace_store(Arc::clone(database) as Arc<dyn TraceStore>)
            .keep_values(KeepValues::All)
    };
    let bench = TestBench::start_with(site, &bench_file, true, &watched).await?;
    let answered = answer_on(site.dir, &bench, workflow_id, request).await;
    bench.close().await;
    answered
}

async fn answer_on(
    project_dir: &Path,
    bench: &TestBench,
    workflow_id: &str,
    request: &TestRequest,
) -> Result<Value, BlokError> {
    let refuse = |why: String| BlokError::invalid_input(why, "cli.test");
    let found = bench.workflows.iter().find(|(id, _)| id == workflow_id);
    let Some((_, workflow)) = found else {
        let have: Vec<&str> = bench.workflows.iter().map(|(id, _)| id.as_str()).collect();
        let have = have.join(", ");
        return Err(refuse(format!(
            "There is no workflow {workflow_id}; there are: {have}"
        )));
    };
    let router = app_router(project_dir, bench, true)?;
    let http = workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
    let mut said = if let Some(http) = http {
        let asked = build_request(&Route::of(http), request).map_err(refuse)?;
        let answer = send(&router, asked).await.map_err(refuse)?;
        let kind = answer
            .headers
            .iter()
            .find(|(name, _)| name == "content-type");
        let text = String::from_utf8_lossy(&answer.bytes);
        let body = answer_body(kind.map_or("", |(_, kind)| kind), &text);
        let headers: serde_json::Map<String, Value> = answer
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect();
        json!({ "status": answer.status, "headers": headers, "body": body })
    } else {
        let input =
            json!({ "body": request.body, "query": request.query, "params": {}, "headers": {} });
        match bench.call(workflow_id, input, CallOptions::default()).await {
            Ok(output) => json!({ "output": output }),
            Err(err) => json!({ "error": { "code": err.code, "message": err.message } }),
        }
    };
    said["run"] = kept_run(&router, workflow_id).await;
    Ok(said)
}

/// The run the request made, once its trace is written; null when none started (a refused request).
async fn kept_run(router: &Router, workflow_id: &str) -> Value {
    let read = |path: String| async move {
        let request = Request::builder().uri(path).header("host", "127.0.0.1");
        let answer = send(router, request.body(Body::empty()).ok()?).await.ok()?;
        serde_json::from_slice::<Value>(&answer.bytes).ok()
    };
    for _ in 0..20 {
        let list = read("/__blok/api/runs?limit=100".to_owned()).await;
        let runs = list.as_ref().and_then(|l| l["runs"].as_array());
        let own = runs.and_then(|runs| runs.iter().find(|r| r["workflowId"] == workflow_id));
        if let Some(id) = own.and_then(|run| run["runId"].as_str())
            && let Some(mut run) = read(format!("/__blok/api/v1/runs/{id}")).await
        {
            // The caller has the file.
            run.as_object_mut().and_then(|r| r.remove("workflow"));
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Value::Null
}

async fn run_case(
    bench: &TestBench,
    router: &Router,
    route: &Route,
    case: &WorkflowTestCase,
) -> Result<(), String> {
    bench
        .setup(&case.setup)
        .await
        .map_err(|e| format!("setup failed: [{}] {}", e.code, e.message))?;
    let request = build_request(route, &case.request)?;
    let Answered {
        status,
        headers,
        bytes,
    } = send(router, request).await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let kind = headers.iter().find(|(name, _)| name == "content-type");
    let sent = route
        .frames
        .as_ref()
        .filter(|_| case.request.frames.is_some());
    let body = match sent {
        Some(frames) if status < 300 => answered_frames(frames, &bytes)?,
        _ => answer_body(kind.map_or("", |(_, kind)| kind), &text),
    };
    check_answer(&case.expect, status, &headers, &body)
        .map_err(|why| format!("{why}\n  got {status}: {}", shorten(&text)))?;
    for check in &case.expect.sql {
        bench.expect_rows(check).await?;
    }
    Ok(())
}

/// The messages of the answer to a request made of messages.
fn answered_frames(frames: &HttpFrames, bytes: &[u8]) -> Result<Value, String> {
    let (answers, whole) = split_frames(frames.prefix, bytes);
    if !whole {
        return Err("the answer ends inside a message".to_owned());
    }
    Ok(json!(answers))
}

/// What a case compares: the JSON, or a live route's events (`[{ id?, event?, data }]`) or lines, or
/// the text.
fn answer_body(kind: &str, text: &str) -> Value {
    if kind.starts_with("text/event-stream") {
        return Value::Array(blok_http::live::parse_events(text));
    }
    let json =
        |text: &str| serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()));
    if kind.starts_with("application/x-ndjson") {
        return text.lines().filter(|l| !l.is_empty()).map(json).collect();
    }
    json(text)
}

fn build_request(route: &Route, req: &TestRequest) -> Result<Request<Body>, String> {
    let method = req.method.clone().unwrap_or_else(|| route.method.clone());
    let path = match &req.path {
        Some(path) => path.clone(),
        None if route.path.contains(':') || route.path.contains('{') => {
            return Err(format!(
                "the route {} has parameters: give the case a \"request\": {{ \"path\" }}",
                route.path
            ));
        }
        None => route.path.clone(),
    };
    let mut uri = path;
    if !req.query.is_empty() {
        let pairs: Vec<String> = req
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect();
        uri.push(if uri.contains('?') { '&' } else { '?' });
        uri.push_str(&pairs.join("&"));
    }
    let mut builder = Request::builder()
        .method(method.to_ascii_uppercase().as_str())
        .uri(uri);
    if let Some(subject) = &req.auth {
        builder = builder.header("authorization", format!("Bearer dev:{subject}"));
    }
    let named = |name: &str| req.headers.keys().any(|k| k.eq_ignore_ascii_case(name));
    let (kind, body) = match &req.frames {
        Some(messages) => framed_body(route, messages, req)?,
        None => test_body(req)?,
    };
    if let Some(kind) = kind.filter(|_| !named("content-type")) {
        builder = builder.header("content-type", kind);
    }
    for (name, value) in &req.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    // The caller is this machine, as for a client of `blokctl dev`: a route may read
    // `${request.ip}`, and a case's `x-forwarded-for` names another address.
    let peer = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    builder = builder.extension(axum::extract::ConnectInfo(peer));
    builder.body(body).map_err(|e| format!("bad request: {e}"))
}

/// `messages` as the route takes them.
fn framed_body<'a>(
    route: &'a Route,
    messages: &[String],
    req: &TestRequest,
) -> Result<(Option<&'a str>, Body), String> {
    let Some(frames) = &route.frames else {
        return Err("the case sends \"frames\", and the route's trigger has none".to_owned());
    };
    if req.body.is_some() || req.lines.is_some() || req.raw_base64.is_some() {
        return Err(ONE_BODY.to_owned());
    }
    let body = join_frames(frames.prefix, messages)?;
    let kind = frames.content_types.first().map(String::as_str);
    Ok((kind, Body::from(body)))
}

const ONE_BODY: &str = "a request has one of \"body\", \"lines\", \"frames\" and \"rawBase64\"";

/// The case's body and the content type it is sent as.
fn test_body(req: &TestRequest) -> Result<(Option<&'static str>, Body), String> {
    match (&req.body, &req.lines, &req.raw_base64) {
        (None, None, None) => Ok((None, Body::empty())),
        (Some(json), None, None) => Ok((Some("application/json"), Body::from(json.to_string()))),
        (None, Some(lines), None) => {
            let text: Vec<String> = lines.iter().map(|line| format!("{line}\n")).collect();
            Ok((Some("application/x-ndjson"), Body::from(text.concat())))
        }
        (None, None, Some(raw)) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map_err(|e| format!("\"rawBase64\" is not base64: {e}"))?;
            Ok((Some("application/octet-stream"), Body::from(bytes)))
        }
        _ => Err(ONE_BODY.to_owned()),
    }
}

/// Percent-encodes a query key or value.
fn encode(raw: &str) -> String {
    raw.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

fn check_answer(
    expect: &HttpExpectation,
    status: u16,
    headers: &[(String, String)],
    body: &Value,
) -> Result<(), String> {
    if let Some(want) = expect.status
        && want != status
    {
        return Err(format!("expected status {want}"));
    }
    for (name, want) in &expect.headers {
        let got = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str());
        if got != Some(want.as_str()) {
            return Err(format!(
                "expected header {name}: {want}, got {}",
                got.unwrap_or("(none)")
            ));
        }
    }
    if let Some(want) = &expect.body
        && let Some(why) = subset_mismatch(want, body, "body")
    {
        return Err(why);
    }
    Ok(())
}

fn shorten(text: &str) -> String {
    let mut out: String = text.chars().take(400).collect();
    if out.len() < text.len() {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{HttpExpectation, Route, TestRequest, build_request, check_answer, encode};

    #[test]
    fn requests_default_to_the_route_and_sign_in_by_subject() {
        let route = Route {
            method: "POST".to_owned(),
            path: "/orders".to_owned(),
            frames: None,
        };
        let req = TestRequest {
            body: Some(json!({ "sku": "a" })),
            auth: Some("alice".to_owned()),
            query: BTreeMap::from([("q".to_owned(), "a b&c".to_owned())]),
            ..TestRequest::default()
        };
        let built = build_request(&route, &req).unwrap();
        assert_eq!(built.method(), "POST");
        assert_eq!(built.uri(), "/orders?q=a%20b%26c");
        assert_eq!(built.headers()["authorization"], "Bearer dev:alice");
        assert_eq!(built.headers()["content-type"], "application/json");
        let params = Route {
            method: "GET".to_owned(),
            path: "/orders/:id".to_owned(),
            frames: None,
        };
        assert!(build_request(&params, &TestRequest::default()).is_err());
        assert_eq!(encode("é"), "%C3%A9");
    }

    #[test]
    fn answers_match_status_headers_and_a_body_subset() {
        let expect = HttpExpectation {
            status: Some(201),
            headers: BTreeMap::from([("Location".to_owned(), "/orders/1".to_owned())]),
            body: Some(json!({ "id": 1 })),
            sql: Vec::new(),
        };
        let headers = [("location".to_owned(), "/orders/1".to_owned())];
        let body = json!({ "id": 1, "sku": "a" });
        assert!(check_answer(&expect, 201, &headers, &body).is_ok());
        assert!(check_answer(&expect, 200, &headers, &body).is_err());
        assert!(check_answer(&expect, 201, &[], &body).is_err());
        assert!(check_answer(&expect, 201, &headers, &json!({ "id": 2 })).is_err());
    }
}
