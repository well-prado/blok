//! End-to-end tests for `blok-triggers`:
//! 1. Modular pluggable runtimes & host readiness doctor (`SystemBinaryProbe` + `FakeBinaryProbe`).
//! 2. Axum HTTP router + `OpenAPI` 3.1 + `AuthPolicy`.
//! 3. Distributed Cron scheduler (exactly-once across competing replicas via `ConcurrencyLeaseStore`).
//! 4. Durable Queue/Outbox worker with retryable release + completion.
//! 5. MCP JSON-RPC 2.0 server (`initialize`, `tools/list`, `tools/call` + auth).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{
    AuthMode, AuthPolicy, BinaryCheckOutcome, BlokError, Entry, HostOs, HttpMethod, HttpTrigger,
    JsonSchema, McpTrigger, NodeContract, OrderedInputs, Principal, ProjectRuntimeConfig,
    RUNTIME_NODEJS, RUNTIME_PYTHON3, RUNTIME_RUBY, RUNTIME_WASI, Step, Trigger, Workflow,
};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, DispatchItem, DispatchStatus, DispatchStore, EngineBuilder,
    FakeBinaryProbe, FixedClock, NodeContext, NodeHandler, RuntimeManager, SystemClock,
};
use blok_http::{Authenticator, HttpRequest, http_binding, openapi_document};
use blok_store_memory::MemoryStore;
use blok_triggers::{
    AxumHttpConfig, CronJob, CronScheduler, CronTickOutcome, McpConfig, McpServer, QueueJobOutcome,
    QueueWorker, SystemBinaryProbe, build_http_router, mcp_axum_router, openapi_router,
};
use chrono::DateTime;
use serde_json::{Value, json};
use tower::ServiceExt;

struct EchoNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    fail_first_retryable: bool,
    delay_ms: u64,
}

#[async_trait]
impl NodeHandler for EchoNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_first_retryable && n == 1 {
            return Err(BlokError::timeout(&self.contract.id));
        }
        Ok(json!({ "echo": input["msg"], "attempt": n }))
    }
}

fn echo_contract(id: &str) -> NodeContract {
    let mut inp = BTreeMap::new();
    inp.insert("msg".to_owned(), JsonSchema::kind("string"));
    let mut out = BTreeMap::new();
    out.insert("echo".to_owned(), JsonSchema::kind("string"));
    out.insert("attempt".to_owned(), JsonSchema::kind("integer"));
    NodeContract::new(
        id,
        JsonSchema::object(inp, vec!["msg".to_owned()]),
        JsonSchema::object(out, vec!["echo".to_owned(), "attempt".to_owned()]).closed(),
    )
}

struct TokenAuth;

#[async_trait]
impl Authenticator for TokenAuth {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let header = req.headers.get("authorization")?.first()?;
        if header == "Bearer ok-token" {
            Some(Principal {
                subject: "usr_1".to_owned(),
                tenant_id: None,
                roles: vec!["admin".to_owned()],
                scopes: vec!["tools:run".to_owned()],
                claims: BTreeMap::new(),
            })
        } else {
            None
        }
    }
}

#[test]
fn modular_runtimes_fail_closed_with_os_install_instructions_when_missing_or_outdated() {
    let mgr = RuntimeManager::with_builtin_catalog();

    // Machine has Python 3.8 (too old) and NO Ruby, while WASI requires zero host binaries!
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("python3", "Python 3.8.10")
        .with_binary("node", "v22.14.0");

    let project = ProjectRuntimeConfig::default()
        .with_default_runtime(RUNTIME_WASI)
        .with_default_runtime("ts") // ADR 0016 legacy alias -> runtime.nodejs
        .with_default_runtime(RUNTIME_PYTHON3)
        .with_default_runtime(RUNTIME_RUBY);

    let report = mgr.check_project_readiness(&project, &probe);
    assert!(!report.ready);
    // ADR 0016 alias normalized with actionable diagnostic
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.contains(RUNTIME_NODEJS))
    );

    let by_id: BTreeMap<&str, _> = report
        .runtimes
        .iter()
        .map(|r| (r.runtime_id.as_str(), r))
        .collect();
    assert!(by_id[RUNTIME_WASI].ready);
    assert!(by_id[RUNTIME_NODEJS].ready);
    assert!(!by_id[RUNTIME_PYTHON3].ready);
    assert!(!by_id[RUNTIME_RUBY].ready);
    assert!(matches!(
        by_id[RUNTIME_PYTHON3].requirements[0].outcome,
        BinaryCheckOutcome::VersionTooOld { .. }
    ));
    assert_eq!(
        by_id[RUNTIME_RUBY].requirements[0].outcome,
        BinaryCheckOutcome::Missing
    );

    let err = mgr.assert_project_ready(&project, &probe).unwrap_err();
    assert_eq!(err.code, "missing_host_runtime");
    assert!(err.message.contains("brew install ruby"));
    assert!(err.message.contains("Python 3"));
    assert!(err.message.contains("3.10.0"));

    // Real machine probe always marks native & WASI ready without failing
    let live_reports = mgr.discover_host_runtimes(&SystemBinaryProbe::new());
    assert!(
        live_reports
            .iter()
            .any(|r| r.runtime_id == RUNTIME_WASI && r.ready)
    );
}

#[tokio::test]
async fn axum_http_and_mcp_routers_serve_workflows_and_enforce_auth() {
    let calls = Arc::new(AtomicU32::new(0));
    let wf = Workflow {
        input: None,
        schema: None,
        name: "Greet".to_owned(),
        description: Some("Greets a caller".to_owned()),
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                aliases: vec![],
                lines: None,
                frames: None,
                live: None,
                stream: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                refused: None,
                cors: None,
                named_limit: false,
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Post,
                path: "/greet/:who".to_owned(),
                accept: None,
                status: Some(201),
                errors: BTreeMap::new(),
                signature: None,
                auth: Some(AuthPolicy {
                    mode: AuthMode::Required,
                    roles: vec!["admin".to_owned()],
                    scopes: vec![],
                    verify: None,
                    access: None,
                    header: None,
                }),
            }),
            mcp: Some(Box::new(McpTrigger {
                tool: Some("greet_user".to_owned()),
                description: Some("Greet via MCP".to_owned()),
                auth: Some(AuthPolicy {
                    mode: AuthMode::Required,
                    roles: vec!["admin".to_owned()],
                    scopes: vec!["tools:run".to_owned()],
                    verify: None,
                    access: None,
                    header: None,
                }),
                ..McpTrigger::default()
            })),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "say".to_owned(),
            node: "demo/echo@1".to_owned(),
            inputs: OrderedInputs::from([("msg".to_owned(), json!("${request.body.msg}"))]),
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
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(EchoNode {
            contract: echo_contract("demo/echo@1"),
            calls,
            fail_first_retryable: false,
            delay_ms: 0,
        }))
        .workflow("workflows/greet@1", wf.clone())
        .build()
        .unwrap();
    let engine = Arc::new(engine);

    let binding = http_binding("workflows/greet@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let doc = openapi_document(
        "Demo",
        "1.0.0",
        &[("workflows/greet@1".to_owned(), wf.clone())],
        &shapes,
    );
    let mcp = Arc::new(
        McpServer::from_workflows(
            Arc::clone(&engine),
            &[("workflows/greet@1".to_owned(), wf)],
            &shapes,
            McpConfig {
                authenticator: Some(Arc::new(TokenAuth)),
                ..McpConfig::default()
            },
        )
        .unwrap(),
    );

    let app = build_http_router(
        vec![binding],
        &engine,
        &AxumHttpConfig {
            authenticator: Some(Arc::new(TokenAuth)),
            ..AxumHttpConfig::default()
        },
    )
    .merge(openapi_router(doc))
    .merge(mcp_axum_router(mcp));

    // 1. Unauthenticated HTTP -> 401
    let res401 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/greet/alice")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"msg":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res401.status(), StatusCode::UNAUTHORIZED);

    // 2. Authenticated HTTP -> 201 Created
    let res201 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/greet/alice")
                .header("authorization", "Bearer ok-token")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"msg":"hello axum"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res201.status(), StatusCode::CREATED);
    let body_bytes = axum::body::to_bytes(res201.into_body(), 1024 * 64)
        .await
        .unwrap();
    let body_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body_json["echo"], "hello axum");

    // 3. OpenAPI 3.1 endpoint works
    let res_spec = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_spec.status(), StatusCode::OK);

    // 4. MCP tools/list + unauthorized tools/call + authorized tools/call
    let mcp_list = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let list_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(mcp_list.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list_json["result"]["tools"][0]["name"], "greet_user");

    let mcp_call_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"greet_user","arguments":{"msg":"no auth"}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let unauth_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(mcp_call_unauth.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(unauth_json["error"]["code"], -32001);

    let mcp_call_ok = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", "Bearer ok-token")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"greet_user","arguments":{"msg":"hello mcp"}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let ok_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(mcp_call_ok.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ok_json["result"]["isError"], false);
    assert!(
        ok_json["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hello mcp")
    );
}

#[tokio::test]
async fn distributed_cron_executes_once_across_competing_replicas_and_queue_worker_retries() {
    let cron_calls = Arc::new(AtomicU32::new(0));
    let queue_calls = Arc::new(AtomicU32::new(0));

    let cron_wf = Workflow {
        input: None,
        schema: None,
        name: "Tick".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Step(Step {
            name: "run".to_owned(),
            node: "cron/echo@1".to_owned(),
            inputs: OrderedInputs::from([("msg".to_owned(), json!("${request.body.msg}"))]),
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
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };
    let queue_wf = Workflow {
        input: None,
        schema: None,
        name: "Job".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Step(Step {
            name: "run".to_owned(),
            node: "queue/echo@1".to_owned(),
            inputs: OrderedInputs::from([("msg".to_owned(), json!("${request.body.msg}"))]),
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
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(EchoNode {
            contract: echo_contract("cron/echo@1"),
            calls: Arc::clone(&cron_calls),
            fail_first_retryable: false,
            delay_ms: 0,
        }))
        .node(Arc::new(EchoNode {
            contract: echo_contract("queue/echo@1"),
            calls: Arc::clone(&queue_calls),
            fail_first_retryable: true,
            delay_ms: 0,
        }))
        .workflow("workflows/tick@1", cron_wf)
        .workflow("workflows/job@1", queue_wf)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let store = Arc::new(MemoryStore::new());
    let base_ms = u64::try_from(
        DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .timestamp_millis(),
    )
    .unwrap();
    let clock = Arc::new(FixedClock::new(base_ms + 60_000));

    // 1. Competing cron replicas share one ConcurrencyLeaseStore -> only replica-a runs
    let job = CronJob::parse(
        "workflows/tick@1",
        "* * * * *",
        Some("UTC"),
        Some(json!({ "msg": "midnight" })),
        60_000,
    )
    .unwrap();
    let replica_a = CronScheduler::new(
        Arc::clone(&engine),
        Arc::clone(&store) as Arc<dyn ConcurrencyLeaseStore>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        "replica-a",
        vec![job.clone()],
    );
    let replica_b = CronScheduler::new(
        Arc::clone(&engine),
        Arc::clone(&store) as Arc<dyn ConcurrencyLeaseStore>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        "replica-b",
        vec![job],
    );

    let out_a = replica_a
        .tick_window(base_ms, base_ms + 60_000)
        .await
        .unwrap();
    let out_b = replica_b
        .tick_window(base_ms, base_ms + 60_000)
        .await
        .unwrap();
    assert!(matches!(out_a[0], CronTickOutcome::Executed { .. }));
    assert!(matches!(out_b[0], CronTickOutcome::SkippedLeaseHeld { .. }));
    assert_eq!(cron_calls.load(Ordering::SeqCst), 1);

    // 2. Durable queue worker retries retryable timeout and succeeds on attempt 2
    store
        .enqueue(&DispatchItem {
            id: "job_99".to_owned(),
            queue: "mail".to_owned(),
            payload: json!({ "msg": "welcome" }),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: base_ms,
            ..DispatchItem::default()
        })
        .await
        .unwrap();
    let worker = QueueWorker::new(
        Arc::clone(&engine),
        Arc::clone(&store) as Arc<dyn DispatchStore>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        "mail",
        "workflows/job@1",
        "worker-1",
    );
    let first = worker.poll_once().await.unwrap().unwrap();
    assert!(matches!(first, QueueJobOutcome::Retried { .. }));
    // The next try waits (BLOK-377).
    clock.advance_ms(2_000);
    let second = worker.poll_once().await.unwrap().unwrap();
    assert!(matches!(second, QueueJobOutcome::Completed { .. }));
    assert!(worker.poll_once().await.unwrap().is_none());
    assert_eq!(queue_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_queue_job_longer_than_its_lease_is_not_claimed_twice() {
    let store = Arc::new(MemoryStore::new());
    let calls = Arc::new(AtomicU32::new(0));
    let wf = Workflow {
        input: None,
        schema: None,
        name: "Slow".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Step(Step {
            name: "run".to_owned(),
            node: "queue/slow@1".to_owned(),
            inputs: OrderedInputs::from([("msg".to_owned(), json!("${request.body.msg}"))]),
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
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(EchoNode {
            contract: echo_contract("queue/slow@1"),
            calls: Arc::clone(&calls),
            fail_first_retryable: false,
            delay_ms: 1_000,
        }))
        .workflow("workflows/slow@1", wf)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    store
        .enqueue(&DispatchItem {
            id: "job_long".to_owned(),
            queue: "slow".to_owned(),
            payload: json!({ "msg": "hi" }),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: 0,
            ..DispatchItem::default()
        })
        .await
        .unwrap();
    let worker = |id: &str| {
        let dispatch = Arc::clone(&store) as Arc<dyn DispatchStore>;
        let clock = Arc::new(SystemClock) as Arc<dyn Clock>;
        QueueWorker::new(
            Arc::clone(&engine),
            dispatch,
            clock,
            "slow",
            "workflows/slow@1",
            id,
        )
        .with_lease_ms(300)
    };
    let (a, b) = (worker("worker-a"), worker("worker-b"));
    // Worker b polls through the whole second the job runs, past three of its leases.
    let rival = async {
        let mut stolen = 0;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if b.poll_once().await.unwrap().is_some() {
                stolen += 1;
            }
        }
        stolen
    };
    let (outcome, stolen) = tokio::join!(a.poll_once(), rival);
    assert!(matches!(
        outcome.unwrap(),
        Some(QueueJobOutcome::Completed { .. })
    ));
    assert_eq!(stolen, 0, "the job was claimed again while it ran");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_queue_job_whose_second_step_fails_once_runs_its_first_step_once() {
    let store = Arc::new(MemoryStore::new());
    let (first, second) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let step = |name: &str, node: &str| {
        Entry::Step(Step {
            name: name.to_owned(),
            node: node.to_owned(),
            inputs: OrderedInputs::from([("msg".to_owned(), json!("${request.body.msg}"))]),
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
    };
    let wf = Workflow {
        input: None,
        schema: None,
        name: "TwoSteps".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![step("one", "queue/one@1"), step("two", "queue/two@1")],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };
    let node = |id: &str, calls: &Arc<AtomicU32>, fail_first_retryable| EchoNode {
        contract: echo_contract(id),
        calls: Arc::clone(calls),
        fail_first_retryable,
        delay_ms: 0,
    };
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(node("queue/one@1", &first, false)))
        .node(Arc::new(node("queue/two@1", &second, true)))
        .workflow("workflows/two@1", wf)
        .journal(Arc::clone(&store) as Arc<dyn blok_engine::RunJournal>)
        .build()
        .unwrap();
    let clock = Arc::new(FixedClock::new(1_000));
    store
        .enqueue(&DispatchItem {
            id: "job_two".to_owned(),
            queue: "two".to_owned(),
            payload: json!({ "msg": "hi" }),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: 0,
            ..DispatchItem::default()
        })
        .await
        .unwrap();
    let worker = QueueWorker::new(
        Arc::new(engine),
        Arc::clone(&store) as Arc<dyn DispatchStore>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        "two",
        "workflows/two@1",
        "worker-1",
    );
    let retried = worker.poll_once().await.unwrap().unwrap();
    assert!(matches!(retried, QueueJobOutcome::Retried { .. }));
    clock.advance_ms(2_000);
    let done = worker.poll_once().await.unwrap().unwrap();
    assert!(matches!(done, QueueJobOutcome::Completed { .. }));
    assert_eq!(
        first.load(Ordering::SeqCst),
        1,
        "the finished step ran again"
    );
    assert_eq!(second.load(Ordering::SeqCst), 2);
    // One run for the job, with as many attempts as the queue made.
    let run = blok_engine::RunJournal::get_run(store.as_ref(), "job:job_two")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.lease.attempt, 2);
    assert_eq!(
        run.lease.next_at_ms, None,
        "the claim never takes a queue job's run"
    );
}

#[tokio::test]
async fn web_parity_cookies_form_urlencoded_redirects_trailing_slash_and_array_body() {
    use blok_http::{JwtHs256Authenticator, sign_jwt_hs256};

    let secret = b"phase0-web-parity-secret";
    let jwt = sign_jwt_hs256(secret, &json!({ "sub": "user-42" }));
    let wf_login: Workflow = serde_json::from_value(json!({
        "name": "Login", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/auth/sign-in", "status": 200, "auth": { "mode": "public" } } },
        "steps": [{ "name": "echo", "node": "demo/echo@1", "inputs": { "msg": "${request.body.email}" } }],
        "result": { "$http": { "status": 302, "headers": {
            "location": "/",
            "set-cookie": [format!("session-id={jwt}; HttpOnly; Path=/"), "csrftoken=tok1; Path=/"]
        } } }
    }))
    .unwrap();
    let wf_me: Workflow = serde_json::from_value(json!({
        "name": "Me", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/api/users/me", "status": 200, "auth": { "mode": "required" } } },
        "steps": [{ "name": "echo", "node": "demo/echo@1", "inputs": { "msg": "${auth.subject}" } }],
        "result": ["${auth.subject}", "${request.cookies.csrftoken}"]
    }))
    .unwrap();
    let wf_problem: Workflow = serde_json::from_value(json!({
        "name": "Problem", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/problem", "status": 200, "auth": { "mode": "public" } } },
        "steps": [{ "name": "echo", "node": "demo/echo@1", "inputs": { "msg": "x" } }],
        "result": { "$http": { "status": 422, "headers": { "content-type": "application/problem+json" },
            "body": { "title": "bad", "status": 422 } } }
    }))
    .unwrap();

    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(EchoNode {
            contract: echo_contract("demo/echo@1"),
            calls: Arc::new(AtomicU32::new(0)),
            fail_first_retryable: false,
            delay_ms: 0,
        }))
        .workflow("workflows/login@1", wf_login.clone())
        .workflow("workflows/me@1", wf_me.clone())
        .workflow("workflows/problem@1", wf_problem.clone())
        .build()
        .unwrap();
    let app = build_http_router(
        vec![
            http_binding("workflows/login@1", &wf_login, &BTreeMap::new())
                .unwrap()
                .unwrap(),
            http_binding("workflows/me@1", &wf_me, &BTreeMap::new())
                .unwrap()
                .unwrap(),
            http_binding("workflows/problem@1", &wf_problem, &BTreeMap::new())
                .unwrap()
                .unwrap(),
        ],
        &Arc::new(engine),
        &AxumHttpConfig {
            authenticator: Some(Arc::new(JwtHs256Authenticator::new(secret.to_vec()))),
            ..AxumHttpConfig::default()
        },
    );

    let login_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/sign-in/")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("email=alice%40acme.dev&password=secret+1"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_res.status(), StatusCode::FOUND);
    assert_eq!(login_res.headers().get("location").unwrap(), "/");
    assert_eq!(login_res.headers().get_all("set-cookie").iter().count(), 2);

    let me_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/users/me/")
                .header("cookie", format!("session-id={jwt}; csrftoken=tok1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_res.status(), StatusCode::OK);
    assert_eq!(me_res.headers()["content-type"], "application/json");
    let me_bytes = axum::body::to_bytes(me_res.into_body(), 8192)
        .await
        .unwrap();
    assert_eq!(&me_bytes[..], br#"["user-42","tok1"]"#);

    // A content-type the workflow sets replaces the JSON one, as it did under axum's `Json`.
    let problem = app
        .oneshot(Request::get("/problem").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(problem.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let types: Vec<_> = problem.headers().get_all("content-type").iter().collect();
    assert_eq!(types, ["application/problem+json"]);
    let body = axum::body::to_bytes(problem.into_body(), 8192)
        .await
        .unwrap();
    assert_eq!(&body[..], br#"{"status":422,"title":"bad"}"#);
}
