//! ADR 0030: what people and tools read hides secrets; what replay reads keeps them while the
//! run is open, and an ended run keeps none (its addenda).
//!
//! 1. A login run's spans, run events, logs and Studio view carry no password or token.
//! 2. A durable run replays a step whose output holds a `token` with the real value.
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{
    BlokError, Entry, HttpMethod, HttpTrigger, JsonSchema, NodeContract, OnTimeout, OrderedInputs,
    Span, Step, Trigger, WaitEntry, WaitSpec, Workflow,
};
use blok_engine::{
    CallOptions, EngineBuilder, Logger, NodeContext, NodeHandler, REDACTED, RunJournal, SpanSink,
    TraceQuery, TraceStore,
};
use blok_http::{AnswerOptions, HttpRequest, answer, http_binding};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const PASSWORD: &str = "pw-pw-pw-pw-http";
const TOKEN: &str = "tok-tok-tok-http";
const REFRESH: &str = "rt_live_refresh";

/// A careless login node: it logs its whole input, password included.
struct LoginNode(NodeContract);

#[async_trait]
impl NodeHandler for LoginNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        ctx.log.info(&format!("login input: {input}"));
        Ok(json!({ "userId": "usr_1", "token": TOKEN, "refreshToken": REFRESH }))
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Logger for Lines {
    fn info(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

#[derive(Default)]
struct Spans(Mutex<Vec<Span>>);

impl SpanSink for Spans {
    fn record(&self, span: Span) {
        self.0.lock().unwrap().push(span);
    }
}

fn object(props: &[(&str, &str)]) -> JsonSchema {
    let names: Vec<String> = props.iter().map(|(n, _)| (*n).to_owned()).collect();
    let props: BTreeMap<String, JsonSchema> = props
        .iter()
        .map(|(n, kind)| ((*n).to_owned(), JsonSchema::kind(kind)))
        .collect();
    JsonSchema::object(props, names).closed()
}

fn step(name: &str, node: &str, inputs: &[(&str, &str)]) -> Entry {
    let mut ordered = OrderedInputs::new();
    for (key, value) in inputs {
        ordered.insert(*key, json!(value));
    }
    Entry::Step(Step {
        name: name.to_owned(),
        node: node.to_owned(),
        inputs: ordered,
        connect: BTreeMap::new(),
        sealed: BTreeMap::new(),
        stream: None,
        condition: None,
        each: None,
        concurrency: None,
        until: None,
        retries: None,
        deadline: None,
        off: false,
        never_store: false,
        on_error: None,
        catch: None,
        undo: None,
        output: None,
    })
}

fn workflow(name: &str, path: &str, steps: Vec<Entry>) -> Workflow {
    Workflow {
        input: None,
        schema: None,
        name: name.to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                aliases: vec![],
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Post,
                path: path.to_owned(),
                accept: None,
                status: Some(200),
                errors: BTreeMap::new(),
                signature: None,
                auth: None,
            }),
            ..Trigger::default()
        }),
        steps,
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    }
}

#[tokio::test]
async fn a_login_run_shows_no_password_or_token_to_observers() {
    let store = Arc::new(MemoryStore::new());
    let lines = Arc::new(Lines::default());
    let spans = Arc::new(Spans::default());
    let mut contract = NodeContract::new(
        "auth/verify@1",
        object(&[("email", "string"), ("password", "string")]),
        object(&[
            ("userId", "string"),
            ("token", "string"),
            ("refreshToken", "string"),
        ]),
    );
    contract.effects = vec!["db".to_owned()]; // durable: input and step output are journaled
    let wf = workflow(
        "Login",
        "/auth/login",
        vec![step(
            "verify",
            "auth/verify@1",
            &[
                ("email", "${request.body.email}"),
                ("password", "${request.body.password}"),
            ],
        )],
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(LoginNode(contract)))
        .workflow("workflows/auth/login@1", wf.clone())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .span_sink(Arc::clone(&spans) as Arc<dyn SpanSink>)
        .logger(Arc::clone(&lines) as Arc<dyn Logger>)
        .redact_keys(["email"])
        .build()
        .unwrap();
    let binding = http_binding("workflows/auth/login@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let req = HttpRequest {
        method: "POST".to_owned(),
        body: json!({ "email": "a@b.dev", "password": PASSWORD }),
        ..HttpRequest::default()
    };
    let res = answer(&binding, &engine, &req, &AnswerOptions::default()).await;
    assert_eq!((res.status, &res.body["token"]), (200, &json!(TOKEN)));

    let query = TraceQuery {
        limit: 5,
        ..TraceQuery::default()
    };
    let run_id = store.query_runs(&query).await.unwrap().remove(0).run_id;
    let record = store.get_run(&run_id).await.unwrap().unwrap();
    let events = store.list_events(&run_id).await.unwrap();
    let studio = engine
        .redactor()
        .value(&json!({ "run": record, "events": events }));
    let seen = [
        (
            "trace spans",
            json!(store.get_spans(&run_id).await.unwrap()),
        ),
        ("exported spans", json!(*spans.0.lock().unwrap())),
        ("run events", json!(events)),
        ("logs", json!(*lines.0.lock().unwrap())),
        ("studio run answer", studio.clone()),
    ];
    for (surface, value) in &seen {
        let text = value.to_string();
        for secret in [PASSWORD, TOKEN, REFRESH, "a@b.dev"] {
            assert!(!text.contains(secret), "{surface} shows {secret}: {text}");
        }
    }
    assert_eq!(studio["run"]["input"]["body"]["password"], REDACTED);
    assert_eq!(studio["run"]["output"]["token"], REDACTED);
    assert_eq!(studio["run"]["output"]["userId"], "usr_1");
    let logs = lines.0.lock().unwrap().join("\n");
    assert!(
        logs.contains("login input: {"),
        "the line itself is kept: {logs}"
    );
    assert!(
        !seen[0].1.as_array().unwrap().is_empty(),
        "the run was traced"
    );

    // The run has ended, so it stores neither the password nor the tokens (BLOK-310).
    assert_eq!(record.input["body"]["password"], REDACTED);
    let verify = store.get_step(&run_id, "verify").await.unwrap().unwrap();
    assert_eq!(verify["token"], REDACTED);
    assert_eq!(verify["userId"], "usr_1");
}

/// Issues a token once; a second call would mean the replay ran it again.
struct IssueNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
}

#[async_trait]
impl NodeHandler for IssueNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "token": format!("{TOKEN}-{n}") }))
    }
}

struct ChargeNode(NodeContract);

#[async_trait]
impl NodeHandler for ChargeNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "chargedWith": input["token"] }))
    }
}

#[tokio::test]
async fn a_replayed_step_reads_the_real_token_from_the_journal() {
    let store = Arc::new(MemoryStore::new());
    let calls = Arc::new(AtomicU32::new(0));
    let mut issue = NodeContract::new("psp/token@1", object(&[]), object(&[("token", "string")]));
    issue.effects = vec!["http".to_owned()];
    let charge = NodeContract::new(
        "psp/charge@1",
        object(&[("token", "string")]),
        object(&[("chargedWith", "string")]),
    );
    let wait = Entry::Wait(WaitEntry {
        name: None,
        wait: WaitSpec {
            duration: Some("1ms".to_owned()),
            until: None,
            event: None,
            timeout: None,
            on_timeout: OnTimeout::Fail,
        },
    });
    let wf = workflow(
        "Pay",
        "/pay",
        vec![
            step("issue", "psp/token@1", &[]),
            wait,
            step("charge", "psp/charge@1", &[("token", "${issue.token}")]),
        ],
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(IssueNode {
            contract: issue,
            calls: Arc::clone(&calls),
        }))
        .node(Arc::new(ChargeNode(charge)))
        .workflow("workflows/pay@1", wf)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();

    let options = CallOptions {
        run_id: Some("run_pay_1".to_owned()),
        ..CallOptions::default()
    };
    let suspended = engine
        .call_with_options("workflows/pay@1", json!({ "body": {} }), options)
        .await
        .unwrap_err();
    assert_eq!(suspended.code, blok_domain::CODE_WORKFLOW_SUSPENDED);
    // The open run holds the real token: its replay reads it.
    let issued = store.get_step("run_pay_1", "issue").await.unwrap().unwrap();
    assert_eq!(issued["token"], format!("{TOKEN}-0"));
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let resumed = engine.resume_run("run_pay_1").await.unwrap();
    let real = format!("{TOKEN}-0");
    assert_eq!(resumed["chargedWith"], real.as_str());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "issue was replayed, not run"
    );

    // The ended run keeps the token under no hidden name; `chargedWith` is not one.
    let record = store.get_run("run_pay_1").await.unwrap().unwrap();
    assert_eq!(
        record.output.as_ref().unwrap()["chargedWith"],
        real.as_str()
    );
    let issued = store.get_step("run_pay_1", "issue").await.unwrap().unwrap();
    assert_eq!(issued["token"], REDACTED);
}

/// `cargo test --release -p blok-http --test redaction -- --ignored --nocapture`
#[test]
#[ignore = "measurement"]
fn measure_redaction_cost() {
    const ROUNDS: u32 = 100_000;
    let redactor = blok_engine::Redactor::new(["iban"]);
    let view = json!({
        "run": {
            "runId": "run_01", "workflowId": "workflows/auth/login@1", "status": "succeeded",
            "input": { "method": "POST", "path": "/auth/login",
                "headers": { "content-type": "application/json", "user-agent": "curl/8" },
                "body": { "email": "a@b.dev", "password": PASSWORD } },
            "output": { "userId": "usr_1", "token": TOKEN, "expiresIn": 900, "refreshToken": REFRESH },
            "createdAtMs": 1, "updatedAtMs": 2, "generation": 1
        },
        "events": [{ "runId": "run_01", "generation": 1, "stepKey": "verify", "kind": "succeeded", "atMs": 2 }]
    });
    let per = |name: &str, f: &dyn Fn()| {
        let start = std::time::Instant::now();
        for _ in 0..ROUNDS {
            f();
        }
        let ns = start.elapsed().as_nanos() / u128::from(ROUNDS);
        println!("{name}: {ns} ns");
    };
    per("studio view of a login run", &|| {
        std::hint::black_box(redactor.value(std::hint::black_box(&view)));
    });
    let plain = "workflows/pay@1 failed with \"timeout\" at psp/charge@1: upstream took 30s";
    per("log line without JSON", &|| {
        std::hint::black_box(redactor.message(std::hint::black_box(plain)));
    });
    let with_json = format!("login input: {}", view["run"]["input"]["body"]);
    per("log line with JSON", &|| {
        std::hint::black_box(redactor.message(std::hint::black_box(&with_json)));
    });
}
