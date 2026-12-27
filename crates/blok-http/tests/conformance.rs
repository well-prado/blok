//! Runs all 52 shared language-neutral conformance tests from
//! `specs/blok-pattern/conformance/cases/*.json` against `blok-domain`, `blok-engine`, and `blok-http`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use blok_domain::{
    BlokError, JsonSchema, NodeContract, ScheduleError, SignatureConfig, Span, Workflow, next_run,
    parse_schedule, workflow_id,
};
use blok_engine::{Clock, EngineBuilder, Logger, NodeContext, NodeHandler, SpanSink};
use blok_http::{AnswerOptions, HeaderValue, HttpRequest, answer, http_binding, verify_signature};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

fn cases_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("specs")
        .join("blok-pattern")
        .join("conformance")
        .join("cases")
}

// ---- Test Ports & Recorders --------------------------------------------------------------

#[derive(Default)]
struct TestPorts {
    journal: Mutex<Vec<String>>,
    counter: Mutex<BTreeMap<String, i64>>,
}

impl TestPorts {
    fn push_note(&self, note: String) -> usize {
        let mut guard = self.journal.lock().unwrap();
        guard.push(note);
        guard.len()
    }

    fn snapshot_journal(&self) -> Vec<String> {
        self.journal.lock().unwrap().clone()
    }

    fn increment(&self, name: &str) -> i64 {
        let mut guard = self.counter.lock().unwrap();
        let entry = guard.entry(name.to_owned()).or_insert(0);
        *entry += 1;
        *entry
    }
}

#[derive(Default)]
struct RecordingSpanSink {
    spans: Mutex<Vec<Span>>,
}

impl SpanSink for RecordingSpanSink {
    fn record(&self, span: Span) {
        self.spans.lock().unwrap().push(span);
    }
}

#[derive(Default)]
struct RecordingLogger {
    errors: Mutex<Vec<String>>,
}

impl Logger for RecordingLogger {
    fn info(&self, _message: &str) {}
    fn error(&self, message: &str) {
        self.errors.lock().unwrap().push(message.to_owned());
    }
}

struct FixedClock(u64);
impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

// ---- The 14 Shared Conformance Nodes -----------------------------------------------------

struct FnNode<F> {
    contract: NodeContract,
    func: F,
}

impl<F, Fut> FnNode<F>
where
    F: Fn(Value, NodeContext) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Value, BlokError>> + Send + 'static,
{
    fn arc(contract: NodeContract, func: F) -> Arc<dyn NodeHandler> {
        Arc::new(Self { contract, func })
    }
}

#[async_trait]
impl<F, Fut> NodeHandler for FnNode<F>
where
    F: Fn(Value, NodeContext) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<Value, BlokError>> + Send,
{
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let owned = NodeContext {
            contract: ctx.contract.clone(),
            log: Arc::clone(&ctx.log),
            metrics: Arc::clone(&ctx.metrics),
            workflow_id: ctx.workflow_id.clone(),
            connections: ctx.connections.clone(),
            run_id: ctx.run_id.clone(),
            step_key: ctx.step_key.clone(),
            attempt: ctx.attempt,
            step_starts: ctx.step_starts,
            sql: ctx.sql.clone(),
            kv: ctx.kv.clone(),
            source: ctx.source.clone(),
            stop: ctx.stop.clone(),
            write: None,
            traceparent: ctx.traceparent.clone(),
            now_ms: ctx.now_ms,
        };
        (self.func)(input, owned).await
    }
}

fn obj(props: Vec<(&str, JsonSchema)>, required: Vec<&str>) -> JsonSchema {
    let map = props
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect::<BTreeMap<_, _>>();
    JsonSchema::object(map, required.into_iter().map(str::to_owned).collect())
}

fn conformance_nodes(ports: &Arc<TestPorts>) -> Vec<Arc<dyn NodeHandler>> {
    let mut list: Vec<Arc<dyn NodeHandler>> = Vec::new();

    // 1. test/add@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/add@1",
            obj(
                vec![
                    ("a", JsonSchema::kind("number")),
                    ("b", JsonSchema::kind("number")),
                ],
                vec!["a", "b"],
            ),
            obj(vec![("sum", JsonSchema::kind("number"))], vec!["sum"]).closed(),
        ),
        |input, _| async move {
            let a = input["a"].as_f64().unwrap();
            let b = input["b"].as_f64().unwrap();
            Ok(json!({ "sum": a + b }))
        },
    ));

    // 2. test/greet@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/greet@1",
            obj(
                vec![
                    ("name", JsonSchema::kind("string")),
                    (
                        "greeting",
                        JsonSchema::kind("string").with_default(json!("Hello")),
                    ),
                ],
                vec!["name"],
            ),
            obj(vec![("text", JsonSchema::kind("string"))], vec!["text"]).closed(),
        ),
        |input, _| async move {
            let name = input["name"].as_str().unwrap();
            let greeting = input["greeting"].as_str().unwrap();
            Ok(json!({ "text": format!("{greeting}, {name}!") }))
        },
    ));

    // 3. test/echo@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/echo@1",
            obj(vec![("value", JsonSchema::any())], vec!["value"]),
            obj(vec![("value", JsonSchema::any())], vec!["value"]).closed(),
        ),
        |input, _| async move { Ok(json!({ "value": input["value"] })) },
    ));

    // 4. test/typed@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/typed@1",
            obj(
                vec![
                    ("count", JsonSchema::kind("integer")),
                    ("ratio", JsonSchema::kind("number").with_default(json!(1))),
                    (
                        "flag",
                        JsonSchema::kind("boolean").with_default(json!(false)),
                    ),
                    (
                        "tags",
                        JsonSchema::array(JsonSchema::kind("string")).with_default(json!([])),
                    ),
                ],
                vec!["count"],
            ),
            obj(
                vec![
                    ("count", JsonSchema::kind("integer")),
                    ("ratio", JsonSchema::kind("number")),
                    ("flag", JsonSchema::kind("boolean")),
                    ("tags", JsonSchema::array(JsonSchema::kind("string"))),
                ],
                vec!["count", "ratio", "flag", "tags"],
            )
            .closed(),
        ),
        |input, _| async move { Ok(input) },
    ));

    // 5. test/items@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/items@1",
            obj(vec![], vec![]),
            obj(
                vec![
                    (
                        "items",
                        JsonSchema::array(
                            obj(
                                vec![
                                    ("sku", JsonSchema::kind("string")),
                                    ("qty", JsonSchema::kind("integer")),
                                ],
                                vec!["sku", "qty"],
                            )
                            .closed(),
                        ),
                    ),
                    ("total", JsonSchema::kind("integer")),
                ],
                vec!["items", "total"],
            )
            .closed(),
        ),
        |_, _| async move {
            Ok(json!({
                "items": [
                    { "sku": "book", "qty": 2 },
                    { "sku": "pen", "qty": 5 }
                ],
                "total": 7
            }))
        },
    ));

    // 6. test/fail@1
    let mut fail_contract = NodeContract::new(
        "test/fail@1",
        obj(
            vec![
                ("code", JsonSchema::kind("string")),
                (
                    "message",
                    JsonSchema::kind("string").with_default(json!("It failed.")),
                ),
            ],
            vec!["code"],
        ),
        obj(vec![], vec![]).closed(),
    );
    fail_contract.errors = vec!["out_of_stock".to_owned(), "card_declined".to_owned()];
    list.push(FnNode::arc(fail_contract, |input, ctx| async move {
        let code = input["code"].as_str().unwrap();
        let msg = input["message"].as_str().unwrap();
        Err(ctx.fail(code, msg))
    }));

    // 7. test/maybe@1
    let mut maybe_contract = NodeContract::new(
        "test/maybe@1",
        obj(
            vec![
                ("ok", JsonSchema::kind("boolean")),
                ("note", JsonSchema::kind("string").with_default(json!(""))),
            ],
            vec!["ok"],
        ),
        obj(vec![("note", JsonSchema::kind("string"))], vec!["note"]).closed(),
    );
    maybe_contract.errors = vec!["refused".to_owned()];
    maybe_contract.effects = vec!["journal:write".to_owned()];
    let p_maybe = Arc::clone(ports);
    list.push(FnNode::arc(maybe_contract, move |input, ctx| {
        let ports = Arc::clone(&p_maybe);
        async move {
            let ok = input["ok"].as_bool().unwrap();
            let note = input["note"].as_str().unwrap().to_owned();
            ports.push_note(note.clone());
            if !ok {
                return Err(ctx.fail("refused", format!("It was refused: {note}")));
            }
            Ok(json!({ "note": note }))
        }
    }));

    // 8. test/record@1
    let mut record_contract = NodeContract::new(
        "test/record@1",
        obj(vec![("note", JsonSchema::kind("string"))], vec!["note"]),
        obj(
            vec![
                ("note", JsonSchema::kind("string")),
                ("position", JsonSchema::kind("integer")),
            ],
            vec!["note", "position"],
        )
        .closed(),
    );
    record_contract.effects = vec!["journal:write".to_owned()];
    let p_rec = Arc::clone(ports);
    list.push(FnNode::arc(record_contract, move |input, _| {
        let ports = Arc::clone(&p_rec);
        async move {
            let note = input["note"].as_str().unwrap().to_owned();
            let pos = ports.push_note(note.clone());
            Ok(json!({ "note": note, "position": pos }))
        }
    }));

    // 9. test/flaky@1 & 10. test/once@1
    for (id, idempotent) in [("test/flaky@1", true), ("test/once@1", false)] {
        let mut contract = NodeContract::new(
            id,
            obj(
                vec![
                    ("name", JsonSchema::kind("string")),
                    ("failures", JsonSchema::kind("integer")),
                    (
                        "refuse",
                        JsonSchema::kind("boolean").with_default(json!(false)),
                    ),
                ],
                vec!["name", "failures"],
            ),
            obj(vec![("calls", JsonSchema::kind("integer"))], vec!["calls"]).closed(),
        );
        contract.errors = vec!["refused".to_owned()];
        contract.effects = vec!["counter:write".to_owned()];
        contract.idempotent = idempotent;
        contract.retries = Some(2);
        let p = Arc::clone(ports);
        list.push(FnNode::arc(contract, move |input, ctx| {
            let ports = Arc::clone(&p);
            async move {
                let name = input["name"].as_str().unwrap();
                let failures = input["failures"].as_i64().unwrap();
                let refuse = input["refuse"].as_bool().unwrap();
                let calls = ports.increment(name);
                if refuse {
                    return Err(ctx.fail("refused", "It was refused."));
                }
                if calls <= failures {
                    return Err(BlokError::unexpected(
                        format!("flaky failure {calls}"),
                        &ctx.contract.id,
                    ));
                }
                Ok(json!({ "calls": calls }))
            }
        }));
    }

    // 11. test/slow@1
    let mut slow_contract = NodeContract::new(
        "test/slow@1",
        obj(vec![("ms", JsonSchema::kind("integer"))], vec!["ms"]),
        obj(vec![("slept", JsonSchema::kind("integer"))], vec!["slept"]).closed(),
    );
    slow_contract.idempotent = true;
    slow_contract.retries = Some(1);
    slow_contract.timeout_ms = Some(40);
    list.push(FnNode::arc(slow_contract, |input, _| async move {
        let ms = input["ms"].as_u64().unwrap();
        tokio::time::sleep(Duration::from_millis(ms)).await;
        Ok(json!({ "slept": ms }))
    }));

    // 12. test/wrong@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/wrong@1",
            obj(vec![], vec![]),
            obj(vec![("n", JsonSchema::kind("number"))], vec!["n"]).closed(),
        ),
        |_, _| async move { Ok(json!({ "n": "not a number" })) },
    ));

    // 13. test/crash@1
    list.push(FnNode::arc(
        NodeContract::new(
            "test/crash@1",
            obj(vec![], vec![]),
            obj(vec![], vec![]).closed(),
        ),
        |_, ctx| async move {
            Err(BlokError::unexpected(
                "the database is down",
                &ctx.contract.id,
            ))
        },
    ));

    // 14. test/empty@1
    let mut empty_contract = NodeContract::new(
        "test/empty@1",
        obj(vec![("name", JsonSchema::kind("string"))], vec!["name"]),
        obj(vec![("text", JsonSchema::kind("string"))], vec!["text"]).closed(),
    );
    empty_contract.implemented = false;
    list.push(FnNode::arc(empty_contract, |_, ctx| async move {
        Err(BlokError::not_implemented(&ctx.contract.id))
    }));

    list
}

// ---- Deserialization of Shared JSON Case Files -------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
enum SecretSpec {
    Plain(String),
    Whsec {
        #[serde(rename = "whsecOf")]
        whsec_of: String,
    },
    Base64 {
        #[serde(rename = "base64Of")]
        base64_of: String,
    },
}

impl SecretSpec {
    fn resolve(&self) -> String {
        match self {
            Self::Plain(s) => s.clone(),
            Self::Whsec { whsec_of } => format!("whsec_{}", BASE64.encode(whsec_of.as_bytes())),
            Self::Base64 { base64_of } => BASE64.encode(base64_of.as_bytes()),
        }
    }
}

#[derive(Deserialize)]
struct ExpectedError {
    code: String,
    node: String,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunSpec {
    call: String,
    input: Value,
    #[serde(default)]
    output: Option<Value>,
    error: Option<ExpectedError>,
    journal: Option<Vec<String>>,
    journal_in_any_order: Option<Vec<String>>,
    journal_lacks: Option<Vec<String>>,
    spans: Option<Vec<Value>>,
    logged: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RawRequestSpec {
    method: String,
    body: Option<Value>,
    query: Option<Value>,
    params: Option<Value>,
    headers: Option<BTreeMap<String, HeaderValue>>,
}

#[derive(Deserialize)]
struct SentRequestSpec {
    to: String,
    request: RawRequestSpec,
    raw: Option<String>,
    now: Option<u64>,
    status: u16,
    body: Value,
    journal: Option<Vec<String>>,
    logged: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct BuiltEntry {
    request: Option<JsonSchema>,
}

#[derive(Deserialize)]
struct CaseSpec {
    name: String,
    #[serde(default)]
    env: BTreeMap<String, SecretSpec>,
    #[serde(default)]
    workflows: BTreeMap<String, Workflow>,
    #[serde(default)]
    built: BTreeMap<String, BuiltEntry>,
    #[serde(default)]
    runs: Vec<RunSpec>,
    #[serde(default)]
    requests: Vec<SentRequestSpec>,
}

#[derive(Deserialize)]
struct SigConfigSpec {
    scheme: blok_domain::SignatureScheme,
    secret: SecretSpec,
    header: Option<String>,
    encoding: Option<blok_domain::SignatureEncoding>,
    prefix: Option<String>,
}

#[derive(Deserialize)]
struct SigCheckSpec {
    raw: String,
    headers: BTreeMap<String, HeaderValue>,
    now: Option<u64>,
    accepted: bool,
}

#[derive(Deserialize)]
struct SigGroupSpec {
    name: String,
    signature: SigConfigSpec,
    checks: Vec<SigCheckSpec>,
}

#[derive(Deserialize)]
struct CaseFile {
    cases: Vec<CaseSpec>,
    #[serde(default)]
    signatures: Vec<SigGroupSpec>,
}

fn span_without_time(span: &Span) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), json!(span.id));
    map.insert("kind".to_owned(), json!(span.kind));
    if let Some(parent) = &span.parent {
        map.insert("parent".to_owned(), json!(parent));
    }
    if let Some(key) = &span.key {
        map.insert("key".to_owned(), json!(key));
    }
    map.insert("attempts".to_owned(), json!(span.attempts));
    map.insert("ok".to_owned(), json!(span.ok));
    if let Some(err) = &span.error {
        map.insert("error".to_owned(), json!(err));
    }
    Value::Object(map)
}

async fn run_case_file(filename: &str) {
    let path = cases_dir().join(filename);
    let raw = fs::read_to_string(&path).expect("conformance json file exists");
    let raw_json: Value = serde_json::from_str(&raw).unwrap();
    let parsed: CaseFile = serde_json::from_str(&raw).unwrap();

    for (case_idx, case) in parsed.cases.iter().enumerate() {
        let env: BTreeMap<String, String> = case
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.resolve()))
            .collect();

        let raw_runs = raw_json["cases"][case_idx]["runs"].as_array();

        for (run_idx, run) in case.runs.iter().enumerate() {
            let ports = Arc::new(TestPorts::default());
            let spans = Arc::new(RecordingSpanSink::default());
            let logger = Arc::new(RecordingLogger::default());

            let mut builder = EngineBuilder::new()
                .env(env.clone())
                .span_sink(Arc::clone(&spans) as Arc<dyn SpanSink>)
                .logger(Arc::clone(&logger) as Arc<dyn Logger>);
            for node in conformance_nodes(&ports) {
                builder = builder.node(node);
            }
            for (wf_name, wf) in &case.workflows {
                let id = workflow_id(wf_name, wf);
                builder = builder.workflow(id.clone(), wf.clone());
                if let Some(built) = case.built.get(&id)
                    && let Some(req_shape) = &built.request
                {
                    builder = builder.built_request(id, req_shape.clone());
                }
            }
            let (engine, shapes) = builder.build().unwrap_or_else(|problems| {
                panic!("{filename} [{}] check failed: {problems:?}", case.name);
            });

            // Verify our Rust static checker derives the exact same `built.request` shape as TS!
            for (id, built) in &case.built {
                if let Some(expected_req) = &built.request {
                    let got_req = &shapes.get(id).expect("shape derived").request;
                    assert_eq!(
                        serde_json::to_value(got_req).unwrap(),
                        serde_json::to_value(expected_req).unwrap(),
                        "{filename} [{}] derived request mismatch for {id}",
                        case.name
                    );
                }
            }

            let has_output_key = raw_runs
                .and_then(|arr| arr.get(run_idx))
                .and_then(|v| v.as_object())
                .is_some_and(|obj| obj.contains_key("output"));

            let result = engine.call(&run.call, run.input.clone()).await;
            match (&result, &run.error) {
                (Ok(out), None) => {
                    if has_output_key {
                        let expected = run.output.clone().unwrap_or(Value::Null);
                        assert_eq!(
                            out, &expected,
                            "{filename} [{}] run {run_idx} output mismatch",
                            case.name
                        );
                    }
                }
                (Err(err), Some(want)) => {
                    assert_eq!(
                        err.code, want.code,
                        "{filename} [{}] run {run_idx} error code mismatch (got message: {})",
                        case.name, err.message
                    );
                    assert_eq!(
                        err.node, want.node,
                        "{filename} [{}] run {run_idx} error node mismatch",
                        case.name
                    );
                    if let Some(msg) = &want.message {
                        assert_eq!(
                            &err.message, msg,
                            "{filename} [{}] run {run_idx} error message mismatch",
                            case.name
                        );
                    }
                }
                (Ok(out), Some(want)) => {
                    panic!(
                        "{filename} [{}] run {run_idx}: expected error {} at {}, got output {out}",
                        case.name, want.code, want.node
                    );
                }
                (Err(err), None) => {
                    panic!(
                        "{filename} [{}] run {run_idx}: unexpected error {err}",
                        case.name
                    );
                }
            }

            if let Some(expected_journal) = &run.journal {
                assert_eq!(
                    &ports.snapshot_journal(),
                    expected_journal,
                    "{filename} [{}] run {run_idx} journal mismatch",
                    case.name
                );
            }
            if let Some(expected_any) = &run.journal_in_any_order {
                let mut got = ports.snapshot_journal();
                let mut want = expected_any.clone();
                got.sort();
                want.sort();
                assert_eq!(
                    got, want,
                    "{filename} [{}] run {run_idx} journalInAnyOrder mismatch",
                    case.name
                );
            }
            if let Some(lacks) = &run.journal_lacks {
                let got = ports.snapshot_journal();
                for forbidden in lacks {
                    assert!(
                        !got.contains(forbidden),
                        "{filename} [{}] run {run_idx} journal should lack \"{forbidden}\", got {got:?}",
                        case.name
                    );
                }
            }
            if let Some(expected_spans) = &run.spans {
                let got: Vec<Value> = spans
                    .spans
                    .lock()
                    .unwrap()
                    .iter()
                    .map(span_without_time)
                    .collect();
                assert_eq!(
                    &got, expected_spans,
                    "{filename} [{}] run {run_idx} spans mismatch",
                    case.name
                );
            }
            if let Some(expected_logged) = &run.logged {
                let got = logger.errors.lock().unwrap().clone();
                assert_eq!(
                    &got, expected_logged,
                    "{filename} [{}] run {run_idx} logged mismatch",
                    case.name
                );
            }
        }

        for (req_idx, sent) in case.requests.iter().enumerate() {
            let ports = Arc::new(TestPorts::default());
            let logger = Arc::new(RecordingLogger::default());
            let mut builder = EngineBuilder::new()
                .env(env.clone())
                .logger(Arc::clone(&logger) as Arc<dyn Logger>);
            for node in conformance_nodes(&ports) {
                builder = builder.node(node);
            }
            for (wf_name, wf) in &case.workflows {
                let id = workflow_id(wf_name, wf);
                builder = builder.workflow(id.clone(), wf.clone());
                if let Some(built) = case.built.get(&id)
                    && let Some(req_shape) = &built.request
                {
                    builder = builder.built_request(id, req_shape.clone());
                }
            }
            let (engine, _) = builder.build().expect("http case builds");
            let wf = engine.workflow(&sent.to).expect("workflow exists");
            let binding = http_binding(&sent.to, wf, &env)
                .expect("binding resolves")
                .expect("http trigger exists");

            let body = sent.request.body.clone().unwrap_or_else(|| {
                sent.raw
                    .as_ref()
                    .map_or_else(|| json!({}), |r| serde_json::from_str(r).unwrap())
            });
            let req = HttpRequest {
                method: sent.request.method.clone(),
                body,
                query: sent.request.query.clone().unwrap_or_else(|| json!({})),
                params: sent.request.params.clone().unwrap_or_else(|| json!({})),
                headers: sent.request.headers.clone().unwrap_or_default(),
            };
            let opts = AnswerOptions {
                raw: sent.raw.as_ref().map(|s| s.as_bytes().to_vec()),
                log: Arc::clone(&logger) as Arc<dyn Logger>,
                clock: Arc::new(FixedClock(sent.now.unwrap_or(0))),
                authenticate: None,
                ..AnswerOptions::default()
            };
            let answered = answer(&binding, &engine, &req, &opts).await;
            assert_eq!(
                answered.status, sent.status,
                "{filename} [{}] request {req_idx} status mismatch (body: {})",
                case.name, answered.body
            );
            assert_eq!(
                answered.body, sent.body,
                "{filename} [{}] request {req_idx} body mismatch",
                case.name
            );
            if let Some(expected_journal) = &sent.journal {
                assert_eq!(
                    &ports.snapshot_journal(),
                    expected_journal,
                    "{filename} [{}] request {req_idx} journal mismatch",
                    case.name
                );
            }
            if let Some(expected_logged) = &sent.logged {
                let got = logger.errors.lock().unwrap().clone();
                assert_eq!(
                    &got, expected_logged,
                    "{filename} [{}] request {req_idx} logged mismatch",
                    case.name
                );
            }
        }
    }

    for group in &parsed.signatures {
        let sig = SignatureConfig {
            scheme: group.signature.scheme,
            secret: group.signature.secret.resolve(),
            header: group.signature.header.clone(),
            encoding: group.signature.encoding,
            prefix: group.signature.prefix.clone(),
        };
        for (idx, check) in group.checks.iter().enumerate() {
            let now = check.now.unwrap_or(0);
            let accepted = verify_signature(&sig, check.raw.as_bytes(), &check.headers, now);
            assert_eq!(
                accepted, check.accepted,
                "{filename} [{}] check {idx} signature mismatch",
                group.name
            );
        }
    }
}

#[tokio::test]
async fn conformance_call() {
    Box::pin(run_case_file("call.json")).await;
}

#[tokio::test]
async fn conformance_workflow() {
    Box::pin(run_case_file("workflow.json")).await;
}

#[tokio::test]
async fn conformance_request() {
    Box::pin(run_case_file("request.json")).await;
}

#[tokio::test]
async fn conformance_http() {
    Box::pin(run_case_file("http.json")).await;
}

// ---- Schedule Conformance (1,344 croner grid run times + DST + errors) -------------------

#[derive(Deserialize)]
struct TimesSpec {
    schedule: String,
    zone: String,
    after: String,
    runs: Vec<String>,
}

#[derive(Deserialize)]
struct UnreadableSpec {
    schedule: String,
    problem: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScheduleFile {
    next: Vec<TimesSpec>,
    unreadable: Vec<UnreadableSpec>,
    never: Vec<String>,
    not_a_zone: Vec<String>,
    grid: Vec<TimesSpec>,
}

#[test]
fn conformance_schedule() {
    let raw = fs::read_to_string(cases_dir().join("schedule.json")).unwrap();
    let file: ScheduleFile = serde_json::from_str(&raw).unwrap();

    for spec in file.next.iter().chain(file.grid.iter()) {
        let parsed = parse_schedule(&spec.schedule).unwrap();
        let mut at: DateTime<Utc> = spec.after.parse().unwrap();
        let mut got = Vec::with_capacity(spec.runs.len());
        for _ in 0..spec.runs.len() {
            at = next_run(&parsed, at, &spec.zone).unwrap();
            got.push(at.to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        assert_eq!(
            got, spec.runs,
            "schedule \"{}\" in {} after {}",
            spec.schedule, spec.zone, spec.after
        );
    }

    let grid_total: usize = file.grid.iter().map(|t| t.runs.len()).sum();
    assert_eq!(grid_total, 14 * 4 * 4 * 6);

    for bad in &file.unreadable {
        let err = parse_schedule(&bad.schedule).unwrap_err();
        assert_eq!(
            err.to_string(),
            bad.problem,
            "unreadable schedule \"{}\"",
            bad.schedule
        );
    }

    let epoch = DateTime::from_timestamp(0, 0).unwrap();
    for never in &file.never {
        let parsed = parse_schedule(never).unwrap();
        let err = next_run(&parsed, epoch, "UTC").unwrap_err();
        assert_eq!(err, ScheduleError::NeverHappens);
    }

    let daily = parse_schedule("0 0 * * *").unwrap();
    for zone in &file.not_a_zone {
        let err = next_run(&daily, epoch, zone).unwrap_err();
        assert!(matches!(err, ScheduleError::InvalidTimeZone(_)));
    }
}
