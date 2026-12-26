//! blok.json `ai` (BLOK-424, ADR 0077): what each call to a model used is added up by day and by
//! run, tries included, at the price of its day; a spent limit stops the next call on every
//! replica. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use async_trait::async_trait;
use blok_domain::{AiTokens, BlokError, NodeContract};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, SqlGateway,
};
use blok_store_sql::SqlStore;
use futures::future::join_all;
use serde_json::{Value, json};

/// 2026-12-26T12:00:00Z.
const NOW: u64 = 1_798_286_400_000;
const DAY: u64 = 86_400_000;

struct Now(AtomicU64);

impl Clock for Now {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A model: `fails` answers a passing error first, once; it uses 1000 tokens to read and 100 to
/// write.
struct Model {
    contract: NodeContract,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl NodeHandler for Model {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if input["fails"] == json!(true) && ctx.attempt == 1 {
            return Err(BlokError::timeout(&self.contract.id));
        }
        Ok(
            json!({ "text": "Hi", "model": format!("{}-2026-10", input["model"].as_str().unwrap()),
            "usage": { "input": 1000, "output": 100 } }),
        )
    }
}

struct App {
    engine: Arc<Engine>,
    clock: Arc<Now>,
    calls: Arc<AtomicUsize>,
}

/// One replica of an app whose answer costs 0.002: 1000 x 1.00 + 100 x 10.00 a million.
fn app(store: &Arc<SqlStore>, name: &str, per_month: f64) -> App {
    let contract = serde_json::from_value(json!({
        "id": "llm/ask@1", "description": "Asks.", "idempotent": true, "retries": 2,
        "effects": ["network"],
        "input": { "type": "object", "properties": { "model": { "type": "string" }, "fails": { "type": "boolean" } }, "required": ["model"] },
        "output": { "type": "object", "additionalProperties": false, "required": ["text", "model", "usage"], "properties": {
            "text": { "type": "string" }, "model": { "type": "string" },
            "usage": { "type": "object", "properties": { "input": { "type": "integer" }, "output": { "type": "integer" } } }
        } }
    }))
    .unwrap();
    let workflow = serde_json::from_value(json!({ "name": name, "version": "1.0.0",
        "steps": [{ "name": "ask", "node": "llm/ask@1",
            "inputs": { "model": "${request.body.model}", "fails": "${request.body.fails}" } }],
        "result": { "text": "${ask.text}" } }))
    .unwrap();
    let ai = serde_json::from_value(json!({
        "prices": { "small*": [{ "since": "2026-12-27", "input": 2, "output": 20 }, { "since": "2026-01-01", "input": 1, "output": 10 }] },
        "limits": { "chat": { "workflows": [format!("{name}/*")], "perMonth": per_month } }
    }))
    .unwrap();
    let (clock, calls) = (
        Arc::new(Now(AtomicU64::new(NOW))),
        Arc::new(AtomicUsize::new(0)),
    );
    let handler = Model {
        contract,
        calls: Arc::clone(&calls),
    };
    let (engine, _) = EngineBuilder::new()
        .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .node(Arc::new(handler))
        .ai(ai)
        .workflow(format!("workflows/{name}/answer@1"), workflow)
        .build()
        .unwrap();
    App {
        engine: Arc::new(engine),
        clock,
        calls,
    }
}

impl App {
    async fn ask(&self, name: &str, run: &str, body: Value) -> Result<Value, BlokError> {
        let options = CallOptions {
            run_id: Some(run.to_owned()),
            ..CallOptions::default()
        };
        let id = format!("workflows/{name}/answer@1");
        let request = json!({ "body": body });
        self.engine.call_with_options(&id, request, options).await
    }

    async fn spent(&self) -> i64 {
        let limits = self.engine.ai_usage().unwrap().limits().await.unwrap();
        limits[0].spent_nanos
    }
}

async fn adds_up_and_stops(store: Arc<SqlStore>, name: &str) {
    let app = app(&store, name, 0.01);
    let ai = app.engine.ai_usage().unwrap();
    let run = |n: u32| format!("{name}-{n}");
    app.ask(name, &run(1), json!({ "model": "small", "fails": false }))
        .await
        .unwrap();
    // The first try fails and says no usage; the second one counts.
    app.ask(name, &run(2), json!({ "model": "small", "fails": true }))
        .await
        .unwrap();
    assert_eq!(app.calls.load(Ordering::SeqCst), 3);
    let now = i64::try_from(NOW).unwrap();
    let days = ai.days(now, now).await.unwrap();
    let mine: Vec<_> = days
        .iter()
        .filter(|d| d.workflow_id.contains(&format!("/{name}/")))
        .collect();
    assert_eq!(mine.len(), 1, "{days:?}");
    let day = mine[0];
    assert_eq!(
        (day.node.as_str(), day.model.as_str()),
        ("llm/ask@1", "small-2026-10")
    );
    assert_eq!((day.spent.calls, day.spent.cost_nanos), (2, 4_000_000));
    let used = AiTokens {
        input: 2000,
        output: 200,
        ..AiTokens::default()
    };
    assert_eq!(day.spent.tokens, used);
    let of_run = ai.run(&run(2)).await.unwrap();
    assert_eq!((of_run.len(), of_run[0].1.cost_nanos), (1, 2_000_000));

    passes_the_limit(&store, &app, name).await;
}

/// From the 27th on it costs twice as much: 0.004 + 2 x 0.004 passes the limit of 0.01.
async fn passes_the_limit(store: &Arc<SqlStore>, app: &App, name: &str) {
    let run = |n: u32| format!("{name}-{n}");
    app.clock.0.store(NOW + DAY, Ordering::SeqCst);
    for n in 3..=4 {
        let body = json!({ "model": "small", "fails": false });
        app.ask(name, &run(n), body).await.unwrap();
    }
    assert_eq!(app.spent().await, 12_000_000);
    let calls = app.calls.load(Ordering::SeqCst);
    let other = self::app(store, name, 0.01);
    other.clock.0.store(NOW + DAY, Ordering::SeqCst);
    for (n, replica) in [(5, app), (6, &other)] {
        let body = json!({ "model": "small", "fails": false });
        let err = replica.ask(name, &run(n), body).await.unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.retryable),
            ("budget_exceeded", false)
        );
        assert!(err.message.contains("0.012 of 0.01"), "{}", err.message);
        assert!(err.message.contains("2027-01-01"), "{}", err.message);
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), calls, "nothing was sent");
    assert_eq!(other.calls.load(Ordering::SeqCst), 0);

    // A new month starts again.
    app.clock.0.store(NOW + 7 * DAY, Ordering::SeqCst);
    let body = json!({ "model": "small", "fails": false });
    app.ask(name, &run(7), body).await.unwrap();
}

/// Many calls at once on two replicas lose no token.
async fn loses_none(store: Arc<SqlStore>, name: &str) {
    let replicas = [app(&store, name, 100.0), app(&store, name, 100.0)];
    let asks = (0..20).map(|n| {
        let (app, run) = (&replicas[n % 2], format!("{name}-many-{n}"));
        async move {
            app.ask(name, &run, json!({ "model": "small", "fails": false }))
                .await
        }
    });
    for answer in join_all(asks).await {
        answer.unwrap();
    }
    assert_eq!(replicas[0].spent().await, 40_000_000);
}

async fn wants_a_price(store: Arc<SqlStore>, name: &str) {
    let app = app(&store, name, 1.0);
    let body = json!({ "model": "large", "fails": false });
    let err = app.ask(name, &format!("{name}-1"), body).await.unwrap_err();
    assert_eq!(err.code, "ai_price_missing");
    assert_eq!(app.calls.load(Ordering::SeqCst), 0);
}

async fn sqlite() -> Arc<SqlStore> {
    Arc::new(SqlStore::in_memory_sqlite().await.unwrap())
}

#[tokio::test]
async fn usage_adds_up_and_a_spent_limit_stops_the_next_call() {
    adds_up_and_stops(sqlite().await, "one").await;
}

#[tokio::test]
async fn calls_at_once_lose_no_token() {
    loses_none(sqlite().await, "many").await;
}

#[tokio::test]
async fn a_limit_refuses_a_model_it_cannot_count() {
    wants_a_price(sqlite().await, "dear").await;
}

#[tokio::test]
async fn on_postgres_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let own = |what: &str| format!("{what}{}", std::process::id());
    adds_up_and_stops(Arc::clone(&store), &own("one")).await;
    loses_none(Arc::clone(&store), &own("many")).await;
    wants_a_price(store, &own("dear")).await;
}
