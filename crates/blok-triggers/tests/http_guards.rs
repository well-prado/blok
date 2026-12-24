//! HTTP triggers for a payment gateway (ADR 0028): `Idempotency-Key` replay, 422 on another body,
//! 409 while the first request runs, a restart, a request that died, two replicas on Postgres, and
//! the 429 of `rateLimit`.
//!
//! Postgres: `BLOK_TEST_POSTGRES_URL=postgres://blok@127.0.0.1:55450/blok_s2`.
//! Cost per request: `BLOK_BENCH=1 cargo test --release -p blok-triggers --test http_guards bench -- --nocapture`.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_precision_loss
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use blok_domain::{
    BlokError, ErrorCategory, HttpRateLimit, JsonSchema, NodeContract, Principal, RateLimitBy,
    Workflow,
};
use blok_engine::{
    Clock, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, SqlGateway, SqlStatement,
    SystemClock, TraceStore,
};
use blok_http::{
    Authenticator, HttpRequest, IdempotencyKeys, KeySlot, REPLAYED_HEADER, RateLimiter,
    http_binding, openapi_document, validate_idempotency_bindings,
};
use blok_store_sql::SqlStore;
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;

const CHARGE: &str = "pay/charge@1";
const PAY: &str = "workflows/pay@1";

/// A charge that counts its runs, can be held at a gate, and declines a negative amount.
struct Charge {
    contract: NodeContract,
    calls: AtomicU32,
    gate: Semaphore,
    entered: Notify,
}

impl Charge {
    fn new(gated: bool) -> Arc<Self> {
        let mut input = BTreeMap::new();
        input.insert("amount".to_owned(), JsonSchema::kind("integer"));
        let mut output = BTreeMap::new();
        output.insert("charged".to_owned(), JsonSchema::kind("integer"));
        output.insert("call".to_owned(), JsonSchema::kind("integer"));
        let mut contract = NodeContract::new(
            CHARGE,
            JsonSchema::object(input, vec!["amount".to_owned()]),
            JsonSchema::object(output, vec!["charged".to_owned(), "call".to_owned()]).closed(),
        );
        contract.errors = vec!["card_declined".to_owned()];
        contract.effects = vec!["network".to_owned()];
        let permits = if gated { 0 } else { Semaphore::MAX_PERMITS };
        Arc::new(Self {
            contract,
            calls: AtomicU32::new(0),
            gate: Semaphore::new(permits),
            entered: Notify::new(),
        })
    }

    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl NodeHandler for Charge {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.entered.notify_one();
        let permit = self.gate.acquire().await;
        drop(permit);
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let amount = input["amount"].as_i64().unwrap_or(0);
        if amount < 0 {
            return Err(BlokError::business(
                "card_declined",
                "The card was declined.",
                CHARGE,
            ));
        }
        Ok(json!({ "charged": amount, "call": call }))
    }
}

/// `Authorization: Bearer <subject>`.
struct Bearer;

#[async_trait]
impl Authenticator for Bearer {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let subject = req
            .headers
            .get("authorization")?
            .first()?
            .strip_prefix("Bearer ")?;
        Some(Principal {
            subject: subject.to_owned(),
            tenant_id: None,
            roles: vec![],
            scopes: vec![],
            claims: BTreeMap::new(),
        })
    }
}

/// The system clock pushed forward by a settable offset.
#[derive(Default)]
struct Shifted(AtomicU64);

impl Clock for Shifted {
    fn now_ms(&self) -> u64 {
        SystemClock.now_ms() + self.0.load(Ordering::SeqCst)
    }
}

fn pay_workflow(guards: &Value) -> Workflow {
    let mut http = json!({
        "method": "POST",
        "path": "/pay",
        "auth": { "mode": "optional" },
        "errors": { "card_declined": 402 },
    });
    if let (Some(http), Some(guards)) = (http.as_object_mut(), guards.as_object()) {
        http.extend(guards.clone());
    }
    serde_json::from_value(json!({
        "name": "pay",
        "trigger": { "http": http },
        "steps": [{ "name": "charge", "node": CHARGE, "inputs": { "amount": "${request.body.amount}" } }],
        "result": "${charge}",
    }))
    .unwrap()
}

/// One server: an engine journaling to `store`, and the router with `keys` for idempotency.
fn replica(
    store: &Arc<SqlStore>,
    keys: Arc<dyn IdempotencyKeys>,
    charge: &Arc<Charge>,
    guards: &Value,
    clock: Arc<dyn Clock>,
) -> Router {
    let node = Arc::clone(charge) as Arc<dyn NodeHandler>;
    served(store, keys, node, guards, clock).0
}

/// The router, and its engine for the test to act as a worker.
fn served(
    store: &Arc<SqlStore>,
    keys: Arc<dyn IdempotencyKeys>,
    node: Arc<dyn NodeHandler>,
    guards: &Value,
    clock: Arc<dyn Clock>,
) -> (Router, Arc<Engine>) {
    let wf = pay_workflow(guards);
    let (engine, _) = EngineBuilder::new()
        .node(node)
        .workflow(PAY, wf.clone())
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        // As `dev` and `serve` do: a traced call gets a run id, so a durable run is journaled.
        .trace_store(Arc::clone(store) as Arc<dyn TraceStore>)
        .clock(Arc::clone(&clock))
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let binding = http_binding(PAY, &wf, &BTreeMap::new()).unwrap().unwrap();
    let app = build_http_router(
        vec![binding],
        &engine,
        &AxumHttpConfig {
            authenticator: Some(Arc::new(Bearer)),
            clock,
            idempotency: Some(keys),
            runs: Some(Arc::clone(store) as Arc<dyn RunJournal>),
            ..AxumHttpConfig::default()
        },
    );
    (app, engine)
}

fn plain(store: &Arc<SqlStore>, charge: &Arc<Charge>, guards: &Value) -> Router {
    replica(
        store,
        Arc::clone(store) as Arc<dyn IdempotencyKeys>,
        charge,
        guards,
        Arc::new(SystemClock),
    )
}

async fn send(
    app: &Router,
    headers: &[(&str, &str)],
    body: &Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/pay")
        .header("content-type", "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn key_as<'a>(key: &'a str, who: &'a str) -> [(&'a str, &'a str); 2] {
    [("idempotency-key", key), ("authorization", who)]
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn required() -> Value {
    json!({ "idempotency": { "required": true, "ttl": "1h" } })
}

#[tokio::test]
async fn a_retry_gets_the_first_answer_and_another_body_gets_422() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let app = plain(&store, &charge, &required());
    let alice = key_as("k-1", "Bearer alice");
    let ten = json!({ "amount": 10 });

    let (status, headers, first) = send(&app, &alice, &ten).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first, json!({ "charged": 10, "call": 1 }));
    assert!(headers.get(REPLAYED_HEADER).is_none());

    let (status, headers, again) = send(&app, &alice, &ten).await;
    assert_eq!((status, &again), (StatusCode::OK, &first));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 1, "a retry does not charge again");

    let (status, _, body) = send(&app, &alice, &json!({ "amount": 11 })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "idempotency_key_reused");
    assert_eq!(charge.calls(), 1);

    // Keys are per caller: Bob's "k-1" is his own request.
    let (status, _, bob) = send(&app, &key_as("k-1", "Bearer bob"), &ten).await;
    assert_eq!((status, bob["call"].as_i64()), (StatusCode::OK, Some(2)));

    let (status, _, body) = send(&app, &[("authorization", "Bearer alice")], &ten).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::BAD_REQUEST, &json!("idempotency_key_required"))
    );
    let (status, _, body) = send(&app, &key_as("two words", "Bearer alice"), &ten).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::BAD_REQUEST, &json!("idempotency_key_invalid"))
    );

    // A declined charge is an answer too: replayed, never tried twice.
    let declined_key = key_as("k-2", "Bearer alice");
    let minus = json!({ "amount": -1 });
    let (status, _, declined) = send(&app, &declined_key, &minus).await;
    assert_eq!(
        (status, &declined["error"]),
        (StatusCode::PAYMENT_REQUIRED, &json!("card_declined"))
    );
    let (status, headers, again) = send(&app, &declined_key, &minus).await;
    assert_eq!((status, &again), (StatusCode::PAYMENT_REQUIRED, &declined));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 3);

    let binding = http_binding(PAY, &pay_workflow(&required()), &BTreeMap::new())
        .unwrap()
        .unwrap();
    assert!(validate_idempotency_bindings(std::slice::from_ref(&binding), false).is_err());
    assert!(validate_idempotency_bindings(&[binding], true).is_ok());

    let doc = openapi_document(
        "Pay",
        "1",
        &[(PAY.to_owned(), pay_workflow(&required()))],
        &BTreeMap::new(),
    );
    let op = &doc["paths"]["/pay"]["post"];
    assert_eq!(op["parameters"][0]["name"], "Idempotency-Key");
    assert_eq!(op["parameters"][0]["required"], true);
    assert!(op["responses"]["409"].is_object() && op["responses"]["422"].is_object());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_while_the_first_runs_gets_409_then_the_answer() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(true);
    let app = plain(&store, &charge, &required());
    let five = json!({ "amount": 5 });

    let first = tokio::spawn({
        let (app, five) = (app.clone(), five.clone());
        async move { send(&app, &key_as("k-9", "Bearer alice"), &five).await }
    });
    charge.entered.notified().await;
    let retries: Vec<_> = (0..16)
        .map(|_| {
            let (app, five) = (app.clone(), five.clone());
            tokio::spawn(async move { send(&app, &key_as("k-9", "Bearer alice"), &five).await })
        })
        .collect();
    for retry in retries {
        let (status, headers, body) = retry.await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(headers["retry-after"], "1");
        assert_eq!(body["error"], "idempotency_key_in_use");
        assert!(body["runId"].as_str().unwrap().starts_with("run_"));
    }

    charge.gate.add_permits(1);
    let (status, _, answer) = first.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let (status, headers, replay) = send(&app, &key_as("k-9", "Bearer alice"), &five).await;
    assert_eq!((status, replay), (StatusCode::OK, answer));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 1);
}

#[tokio::test]
async fn a_restart_replays_from_the_database() {
    let path = std::env::temp_dir().join(format!("{}.sqlite", unique("blok-idem")));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let before = Charge::new(false);
    let store = Arc::new(SqlStore::connect(&url).await.unwrap());
    let app = plain(&store, &before, &required());
    let (status, _, answer) = send(
        &app,
        &key_as("k-r", "Bearer alice"),
        &json!({ "amount": 7 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    drop((app, store));

    let after = Charge::new(false);
    let store = Arc::new(SqlStore::connect(&url).await.unwrap());
    let app = plain(&store, &after, &required());
    let (status, headers, replay) = send(
        &app,
        &key_as("k-r", "Bearer alice"),
        &json!({ "amount": 7 }),
    )
    .await;
    assert_eq!((status, replay), (StatusCode::OK, answer));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(after.calls(), 0, "the new process does not charge again");
    drop(std::fs::remove_file(&path));
}

/// Keys whose answer is never written, as if the process died right after the run ended.
struct LosesAnswers(Arc<SqlStore>);

#[async_trait]
impl IdempotencyKeys for LosesAnswers {
    async fn claim(
        &self,
        slot: &KeySlot,
        record: &str,
        now_ms: u64,
    ) -> Result<Option<String>, BlokError> {
        self.0.claim(slot, record, now_ms).await
    }
    async fn settle(&self, _: &KeySlot, _: &str, _: &str, _: u64) -> Result<bool, BlokError> {
        Err(BlokError::unexpected("connection reset", "test"))
    }
    async fn release(&self, slot: &KeySlot, held: &str) -> Result<bool, BlokError> {
        self.0.release(slot, held).await
    }
}

#[tokio::test]
async fn a_request_that_died_after_its_run_is_answered_from_the_journal() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let dying = replica(
        &store,
        Arc::new(LosesAnswers(Arc::clone(&store))),
        &charge,
        &required(),
        Arc::new(SystemClock),
    );
    let healthy = plain(&store, &charge, &required());

    for (key, amount, status) in [
        ("k-ok", 3, StatusCode::OK),
        ("k-no", -3, StatusCode::PAYMENT_REQUIRED),
    ] {
        let body = json!({ "amount": amount });
        let (first, _, answer) = send(&dying, &key_as(key, "Bearer alice"), &body).await;
        assert_eq!(first, status);
        let (again, headers, replay) = send(&healthy, &key_as(key, "Bearer alice"), &body).await;
        assert_eq!((again, &replay), (status, &answer), "{key}");
        assert_eq!(headers[REPLAYED_HEADER], "true");
    }
    assert_eq!(charge.calls(), 2, "the journal answered; nothing ran twice");
}

/// Answers a token, or refuses a negative amount.
struct Login(NodeContract);

#[async_trait]
impl NodeHandler for Login {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["amount"].as_i64() < Some(0) {
            return Err(ctx.fail("card_declined", "no"));
        }
        Ok(json!({ "token": "plain-blok-310" }))
    }
}

/// BLOK-310: once the key holds the answer, its run forgets the token; until then a request that
/// died still gets it from the journal.
#[tokio::test]
async fn a_run_keeps_its_token_only_until_its_key_holds_the_answer() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let mut contract = NodeContract::new(CHARGE, JsonSchema::any(), JsonSchema::any());
    contract.errors = vec!["card_declined".to_owned()];
    contract.effects = vec!["network".to_owned()];
    let app = |keys: Arc<dyn IdempotencyKeys>| {
        let node = Arc::new(Login(contract.clone())) as Arc<dyn NodeHandler>;
        served(&store, keys, node, &required(), Arc::new(SystemClock)).0
    };
    let healthy = app(Arc::clone(&store) as Arc<dyn IdempotencyKeys>);
    let dying = app(Arc::new(LosesAnswers(Arc::clone(&store))));
    let outputs = || async {
        let runs = json!({ "sql": "SELECT run_id FROM blok_runs ORDER BY created_at_ms" });
        let runs: SqlStatement = serde_json::from_value(runs).unwrap();
        let mut all = Vec::new();
        for row in &store.run(&[runs]).await.unwrap()[0].rows {
            let id = row["run_id"].as_str().unwrap();
            let run = store.get_run(id).await.unwrap().unwrap();
            let steps = store.stored_values(id).await.unwrap().steps;
            assert!(!format!("{steps:?}").contains("plain-blok-310"));
            all.push(run.output.unwrap()["token"].clone());
        }
        all
    };
    let body = json!({ "amount": 1 });
    let want = json!({ "token": "plain-blok-310" });

    let (_, _, first) = send(&healthy, &key_as("k1", "Bearer a"), &body).await;
    assert_eq!(first, want);
    assert_eq!(outputs().await, [json!("[REDACTED]")]);
    let (_, headers, again) = send(&healthy, &key_as("k1", "Bearer a"), &body).await;
    assert_eq!(
        (again, &headers[REPLAYED_HEADER]),
        (want.clone(), &"true".parse().unwrap())
    );

    send(&dying, &key_as("k2", "Bearer a"), &body).await;
    assert!(outputs().await.contains(&json!("plain-blok-310")));
    let (_, _, late) = send(&healthy, &key_as("k2", "Bearer a"), &body).await;
    assert_eq!(late, want);
    assert_eq!(outputs().await, [json!("[REDACTED]"), json!("[REDACTED]")]);
}

/// Keys whose first claim is stored and then reported lost: the claimant answers 503 and its run
/// never starts, as if it died between the two.
struct DiesAfterClaim(Arc<SqlStore>, AtomicU32);

#[async_trait]
impl IdempotencyKeys for DiesAfterClaim {
    async fn claim(
        &self,
        slot: &KeySlot,
        record: &str,
        now_ms: u64,
    ) -> Result<Option<String>, BlokError> {
        let held = self.0.claim(slot, record, now_ms).await?;
        if self.1.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(BlokError::unexpected("process died", "test"));
        }
        Ok(held)
    }
    async fn settle(
        &self,
        slot: &KeySlot,
        held: &str,
        record: &str,
        until: u64,
    ) -> Result<bool, BlokError> {
        self.0.settle(slot, held, record, until).await
    }
    async fn release(&self, slot: &KeySlot, held: &str) -> Result<bool, BlokError> {
        self.0.release(slot, held).await
    }
}

#[tokio::test]
async fn a_claim_whose_run_never_started_is_taken_over_after_the_grace() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let clock = Arc::new(Shifted::default());
    let app = replica(
        &store,
        Arc::new(DiesAfterClaim(Arc::clone(&store), AtomicU32::new(0))),
        &charge,
        &required(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    let alice = key_as("k-d", "Bearer alice");
    let body = json!({ "amount": 4 });
    assert_eq!(
        send(&app, &alice, &body).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        send(&app, &alice, &body).await.0,
        StatusCode::CONFLICT,
        "within the grace"
    );
    clock
        .0
        .store(blok_http::idempotency::CLAIM_GRACE_MS, Ordering::SeqCst);
    let (status, _, answer) = send(&app, &alice, &body).await;
    assert_eq!(
        (status, answer["charged"].as_i64()),
        (StatusCode::OK, Some(4))
    );
    assert_eq!(send(&app, &alice, &body).await.2, answer);
    assert_eq!(charge.calls(), 1);
}

/// Fails its first attempt the way the engine reports a durable run released for a retry (A2:
/// `run_retrying`, the run id in the details), then charges.
struct Flaky(Arc<Charge>);

#[async_trait]
impl NodeHandler for Flaky {
    fn contract(&self) -> &NodeContract {
        &self.0.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.0.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let details = json!({ "runId": ctx.run_id, "cause": "timeout" });
            return Err(BlokError::new(
                "run_retrying",
                "The PSP timed out; the run is retried later.",
                CHARGE,
                ErrorCategory::Timeout,
            )
            .with_retryable(true)
            .with_details(details));
        }
        let call = self.0.calls();
        Ok(json!({ "charged": input["amount"], "call": call }))
    }
}

#[tokio::test]
async fn a_key_answered_retrying_gets_the_run_result_once_it_completes() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let clock = Arc::new(Shifted::default());
    let charge = Charge::new(false);
    let (app, engine) = served(
        &store,
        Arc::clone(&store) as Arc<dyn IdempotencyKeys>,
        Arc::new(Flaky(Arc::clone(&charge))),
        &required(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    let alice = key_as("k-retry", "Bearer alice");
    let body = json!({ "amount": 8 });

    let (status, _, first) = send(&app, &alice, &body).await;
    assert_eq!(
        (status, &first["status"]),
        (StatusCode::ACCEPTED, &json!("retrying"))
    );
    let run_id = first["runId"].as_str().unwrap().to_owned();
    assert!(run_id.starts_with("run_"), "{first}");

    // While the run waits for its retry, the same key gets the same 202, not a second charge.
    let (status, headers, again) = send(&app, &alice, &body).await;
    assert_eq!((status, &again), (StatusCode::ACCEPTED, &first));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 1);

    // A worker retries it once its backoff is over.
    clock.0.store(600_000, Ordering::SeqCst);
    let retried = engine.process_claimed(8).await.unwrap();
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].0, run_id);
    assert!(retried[0].1.is_ok(), "{:?}", retried[0].1);

    let (status, headers, result) = send(&app, &alice, &body).await;
    assert_eq!(
        (status, result),
        (StatusCode::OK, json!({ "charged": 8, "call": 2 }))
    );
    assert_eq!(headers[REPLAYED_HEADER], "true");
    let (_, _, settled) = send(&app, &alice, &body).await;
    assert_eq!(settled["call"], 2, "settled once the run ended");
    assert_eq!(charge.calls(), 2, "one failed attempt, one charge");
}

/// CORE-3: `ttl` counts from the run's end. A run open longer than it kept its key, so the retry of
/// a client that waited is not a second charge.
#[tokio::test]
async fn an_open_run_holds_its_key_past_the_ttl() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let clock = Arc::new(Shifted::default());
    let charge = Charge::new(false);
    let (app, _engine) = served(
        &store,
        Arc::clone(&store) as Arc<dyn IdempotencyKeys>,
        Arc::new(Flaky(Arc::clone(&charge))),
        &required(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    let alice = key_as("k-long", "Bearer alice");
    let body = json!({ "amount": 8 });
    let (status, _, first) = send(&app, &alice, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    clock.0.store(3 * 60 * 60 * 1_000, Ordering::SeqCst);
    let (status, headers, again) = send(&app, &alice, &body).await;
    assert_eq!((status, &again), (StatusCode::ACCEPTED, &first));
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 1, "still the one run");
}

/// CORE-27: an answer that means "try again" does not hold the key.
#[tokio::test]
async fn an_error_in_retry_on_frees_the_key() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let guards = json!({ "idempotency": { "required": true, "retryOn": ["card_declined"] } });
    let app = plain(&store, &charge, &guards);
    let alice = key_as("k-again", "Bearer alice");
    let minus = json!({ "amount": -1 });
    for calls in 1..=2 {
        let (status, headers, _) = send(&app, &alice, &minus).await;
        assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
        assert!(headers.get(REPLAYED_HEADER).is_none());
        assert_eq!(charge.calls(), calls);
    }
    let ok = key_as("k-kept", "Bearer alice");
    let one = json!({ "amount": 1 });
    let (_, _, first) = send(&app, &ok, &one).await;
    let (_, headers, again) = send(&app, &ok, &one).await;
    assert_eq!(
        (&again, &headers[REPLAYED_HEADER]),
        (&first, &"true".parse().unwrap())
    );
}

/// CORE-50: a session the app opens itself (`sid`) scopes an anonymous caller's keys.
#[tokio::test]
async fn an_anonymous_callers_keys_are_scoped_by_the_session_cookie() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let guards = json!({ "idempotency": { "required": true, "cookie": "sid" } });
    let app = plain(&store, &charge, &guards);
    let one = json!({ "amount": 1 });
    let key = ("idempotency-key", "k-c");
    let ana = [key, ("cookie", "theme=dark; sid=ana")];
    let (_, _, first) = send(&app, &ana, &one).await;
    let (_, headers, again) = send(&app, &ana, &one).await;
    assert_eq!(again, first);
    assert_eq!(headers[REPLAYED_HEADER], "true");
    for other in [vec![key, ("cookie", "sid=bia")], vec![key]] {
        let (status, headers, body) = send(&app, &other, &one).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get(REPLAYED_HEADER).is_none(), "{body}");
        assert_ne!(body, first);
    }
    // A caller BLOK signed in keeps the scope of its subject, whatever cookie it sends.
    let signed = [
        key,
        ("authorization", "Bearer alice"),
        ("cookie", "sid=ana"),
    ];
    let (_, headers, _) = send(&app, &signed, &one).await;
    assert!(headers.get(REPLAYED_HEADER).is_none());
    let moved = [key, ("authorization", "Bearer alice"), ("cookie", "sid=x")];
    let (_, headers, _) = send(&app, &moved, &one).await;
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 4);
}

/// A sender that puts the secret itself in a header, through a
/// rotation; what the guards refuse is counted by route.
#[tokio::test]
async fn a_token_webhook_takes_both_secrets_of_a_rotation() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let token =
        json!({ "scheme": "token", "secret": "ASAAS_TOKEN", "header": "asaas-access-token" });
    let mut wf = pay_workflow(&json!({ "signature": token }));
    wf.trigger.as_mut().unwrap().http.as_mut().unwrap().path = "/hooks/asaas".to_owned();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::clone(&charge) as Arc<dyn NodeHandler>)
        .workflow(PAY, wf.clone())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let post = |app: Router, given: Option<&'static str>| async move {
        let mut req = Request::post("/hooks/asaas").header("content-type", "application/json");
        if let Some(given) = given {
            req = req.header("asaas-access-token", given);
        }
        let req = req.body(Body::from(r#"{"amount":1}"#)).unwrap();
        app.oneshot(req).await.unwrap().status()
    };
    let rotating = env(&[("ASAAS_TOKEN", "new"), ("ASAAS_TOKEN_PREVIOUS", "old")]);
    let binding = http_binding(PAY, &wf, &rotating).unwrap().unwrap();
    assert!(!format!("{binding:?}").contains("\"old\""), "{binding:?}");
    let config = AxumHttpConfig::default;
    let app = build_http_router(vec![binding], &engine, &config());
    assert_eq!(post(app.clone(), Some("new")).await, StatusCode::OK);
    assert_eq!(post(app.clone(), Some("old")).await, StatusCode::OK);
    assert_eq!(
        post(app.clone(), Some("bad")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(post(app, None).await, StatusCode::UNAUTHORIZED);
    let done = env(&[("ASAAS_TOKEN", "new")]);
    let binding = http_binding(PAY, &wf, &done).unwrap().unwrap();
    let app = build_http_router(vec![binding], &engine, &config());
    assert_eq!(post(app, Some("old")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(charge.calls(), 2);
    let counted = blok_http::guard_metrics::guard_counts();
    let refused = ("POST /hooks/asaas".to_owned(), "invalid_signature", 3);
    assert!(counted.contains(&refused), "{counted:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replicas_on_postgres_run_a_key_once() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: set BLOK_TEST_POSTGRES_URL");
        return;
    };
    let charge = Charge::new(true);
    let replicas = [
        plain(
            &Arc::new(SqlStore::connect(&dsn).await.unwrap()),
            &charge,
            &required(),
        ),
        plain(
            &Arc::new(SqlStore::connect(&dsn).await.unwrap()),
            &charge,
            &required(),
        ),
    ];
    let key = unique("k-pg");
    let body = json!({ "amount": 42 });
    let sends: Vec<_> = (0..20)
        .map(|i| {
            let (app, key, body) = (replicas[i % 2].clone(), key.clone(), body.clone());
            tokio::spawn(async move { send(&app, &key_as(&key, "Bearer alice"), &body).await })
        })
        .collect();
    charge.entered.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    charge.gate.add_permits(1);

    let (mut ran, mut busy, mut replayed) = (0, 0, 0);
    for sent in sends {
        let (status, headers, answer) = sent.await.unwrap();
        match status {
            StatusCode::CONFLICT => busy += 1,
            StatusCode::OK if headers.contains_key(REPLAYED_HEADER) => replayed += 1,
            StatusCode::OK => {
                ran += 1;
                assert_eq!(answer, json!({ "charged": 42, "call": 1 }));
            }
            other => panic!("unexpected {other}: {answer}"),
        }
    }
    assert_eq!(
        ran, 1,
        "one replica ran it ({busy} saw it running, {replayed} replayed)"
    );
    assert!(busy > 0, "the requests overlapped");
    for app in &replicas {
        let (status, headers, answer) = send(app, &key_as(&key, "Bearer alice"), &body).await;
        assert_eq!((status, &answer["call"]), (StatusCode::OK, &json!(1)));
        assert_eq!(headers[REPLAYED_HEADER], "true");
    }
    assert_eq!(charge.calls(), 1, "two replicas, one charge");
}

#[tokio::test]
async fn a_caller_over_the_limit_gets_429_with_retry_after() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let charge = Charge::new(false);
    let app = plain(
        &store,
        &charge,
        &json!({ "rateLimit": { "limit": 2, "per": "1m" } }),
    );
    let one = json!({ "amount": 1 });

    let alice = [("authorization", "Bearer alice")];
    for _ in 0..2 {
        assert_eq!(send(&app, &alice, &one).await.0, StatusCode::OK);
    }
    let (status, headers, body) = send(&app, &alice, &one).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers["retry-after"], "30");
    assert_eq!(body["error"], "rate_limited");
    assert_eq!(
        send(&app, &[("authorization", "Bearer bob")], &one).await.0,
        StatusCode::OK
    );

    // Anonymous callers count by address: the entry the load balancer appended.
    let from = |ip: &'static str| [("x-forwarded-for", ip)];
    assert_eq!(
        send(&app, &from("6.6.6.6, 198.51.100.1"), &one).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, &from("7.7.7.7, 198.51.100.1"), &one).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, &from("198.51.100.1"), &one).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        send(&app, &from("198.51.100.2"), &one).await.0,
        StatusCode::OK
    );
    // CORE-38: a proxy that adds its entry as a header line of its own, with a port, still
    // names the same caller.
    let own_line = [
        ("x-forwarded-for", "6.6.6.6"),
        ("x-forwarded-for", "198.51.100.2:51234"),
    ];
    assert_eq!(send(&app, &own_line, &one).await.0, StatusCode::OK);
    assert_eq!(
        send(&app, &from("198.51.100.2"), &one).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(charge.calls(), 7, "a refused request runs nothing");
}

/// Microseconds per request over `n` sequential requests, after a warm-up.
async fn per_request(
    app: &Router,
    n: usize,
    headers: impl Fn(usize) -> Vec<(String, String)>,
) -> f64 {
    let body = json!({ "amount": 1 });
    let call = |i: usize| {
        let hs = headers(i);
        let app = app.clone();
        let body = body.clone();
        async move {
            let pairs: Vec<(&str, &str)> =
                hs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let (status, _, answer) = send(&app, &pairs, &body).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
    };
    for i in 0..n / 10 {
        call(usize::MAX - i).await;
    }
    let start = Instant::now();
    for i in 0..n {
        call(i).await;
    }
    start.elapsed().as_secs_f64() * 1e6 / n as f64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bench_cost_per_request() {
    if std::env::var("BLOK_BENCH").is_err() {
        return;
    }
    let limiter = RateLimiter::new(&HttpRateLimit {
        limit: u32::MAX,
        per: "1s".to_owned(),
        by: RateLimitBy::Ip,
        shared: false,
    })
    .unwrap();
    let callers: Vec<String> = (0..1_000)
        .map(|i| format!("10.0.{}.{}", i / 256, i % 256))
        .collect();
    let start = Instant::now();
    for i in 0..1_000_000 {
        assert!(limiter.check(&callers[i % 1_000], 0).is_none());
    }
    println!(
        "rateLimit check alone: {:.0} ns",
        start.elapsed().as_secs_f64() * 1e9 / 1e6
    );

    let sqlite = format!(
        "sqlite://{}?mode=rwc",
        std::env::temp_dir()
            .join(format!("{}.sqlite", unique("blok-bench")))
            .display()
    );
    let mut dbs = vec![("sqlite file", sqlite)];
    if let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        dbs.push(("postgres", dsn));
    }
    let n = 2_000;
    let who = |_: usize| vec![("authorization".to_owned(), "Bearer alice".to_owned())];
    for (label, url) in dbs {
        let store = Arc::new(SqlStore::connect(&url).await.unwrap());
        let charge = Charge::new(false);
        let unguarded = plain(&store, &charge, &json!({}));
        let capped = plain(
            &store,
            &charge,
            &json!({ "rateLimit": { "limit": 1_000_000_000, "per": "1s" } }),
        );
        let idem = plain(&store, &charge, &json!({ "idempotency": {} }));
        // Three interleaved rounds, the best of each: one slow round (a checkpoint, a GC) is noise.
        let mut best = [f64::MAX; 4];
        for _ in 0..3 {
            let run = unique("bench");
            let keyed = |i: usize| {
                let mut hs = who(i);
                hs.push(("idempotency-key".to_owned(), format!("{run}-{i}")));
                hs
            };
            let took = [
                per_request(&unguarded, n, who).await,
                per_request(&capped, n, who).await,
                per_request(&idem, n, &keyed).await,
                per_request(&idem, n, |_| keyed(0)).await,
            ];
            for (low, t) in best.iter_mut().zip(took) {
                *low = low.min(t);
            }
        }
        let [base, rate, fresh, replay] = best;
        println!(
            "{label}: plain {base:.1} µs | rateLimit {rate:.1} µs ({:+.1}) | idempotency new key {fresh:.1} µs ({:+.1}) | replay {replay:.1} µs",
            rate - base,
            fresh - base
        );
    }
}

/// A signed webhook route (`github` scheme) over `store`.
fn hook_app(store: &Arc<SqlStore>, charge: &Arc<Charge>) -> Router {
    let wf = pay_workflow(&json!({ "signature": { "scheme": "github", "secret": "HOOK_SECRET" } }));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::clone(charge) as Arc<dyn NodeHandler>)
        .workflow(PAY, wf.clone())
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(store) as Arc<dyn TraceStore>)
        .build()
        .unwrap();
    let env = BTreeMap::from([("HOOK_SECRET".to_owned(), "s3cret".to_owned())]);
    let binding = http_binding(PAY, &wf, &env).unwrap().unwrap();
    build_http_router(
        vec![binding],
        &Arc::new(engine),
        &AxumHttpConfig {
            idempotency: Some(Arc::clone(store) as Arc<dyn IdempotencyKeys>),
            runs: Some(Arc::clone(store) as Arc<dyn RunJournal>),
            ..AxumHttpConfig::default()
        },
    )
}

async fn deliver(app: &Router, id: &str, body: &Value) -> (StatusCode, HeaderMap, Value) {
    let sig = format!(
        "sha256={}",
        blok_http::sign_hmac_hex(b"s3cret", body.to_string().as_bytes())
    );
    send(
        app,
        &[("x-github-delivery", id), ("x-hub-signature-256", &sig)],
        body,
    )
    .await
}

#[tokio::test]
async fn a_signed_delivery_runs_once_and_a_failed_one_runs_again() {
    let path = std::env::temp_dir().join(format!("{}.sqlite", unique("blok-hook")));
    let store = Arc::new(
        SqlStore::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .unwrap(),
    );
    let charge = Charge::new(false);
    let app = hook_app(&store, &charge);

    let (status, _, _) = deliver(&app, "d-1", &json!({ "amount": 5 })).await;
    assert_eq!(status, StatusCode::OK);
    // The same signed delivery sent again (a captured copy) runs nothing.
    let (status, headers, body) = deliver(&app, "d-1", &json!({ "amount": 5 })).await;
    assert_eq!(
        (status, body["status"].as_str()),
        (StatusCode::OK, Some("duplicate"))
    );
    assert_eq!(headers[REPLAYED_HEADER], "true");
    assert_eq!(charge.calls(), 1);

    // A delivery that failed is not remembered: the provider's retry runs again.
    let (status, _, _) = deliver(&app, "d-2", &json!({ "amount": -1 })).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
    let (status, _, _) = deliver(&app, "d-2", &json!({ "amount": -1 })).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
    assert_eq!(charge.calls(), 3);

    // A bad signature is refused before any of this.
    let forged = send(
        &app,
        &[
            ("x-github-delivery", "d-3"),
            ("x-hub-signature-256", "sha256=00"),
        ],
        &json!({ "amount": 1 }),
    )
    .await;
    assert_eq!(forged.0, StatusCode::UNAUTHORIZED);
}
