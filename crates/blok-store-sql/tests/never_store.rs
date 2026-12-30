//! BLOK-750 (ADR 0083): the passes of a `continuous` workflow leave no run each, whether they find
//! nothing or fail, on `SQLite` and on Postgres (`BLOK_TEST_POSTGRES_URL`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, MadeUp, NodeContext, NodeHandler, RunJournal, SqlGateway,
    TraceQuery, TraceStore,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

/// Asks a service outside, which may be away.
struct Ask {
    contract: NodeContract,
    away: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Ask {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        if self.away.load(Ordering::SeqCst) {
            let away = BlokError::new("away", "No.", "test/ask@1", ErrorCategory::Dependency);
            return Err(away.with_retryable(true));
        }
        Ok(json!({ "new": false }))
    }
}

fn engine(store: &Arc<SqlStore>, away: &Arc<AtomicBool>, name: &str) -> Engine {
    let mut contract = NodeContract::new("test/ask@1", JsonSchema::any(), JsonSchema::any());
    contract.effects = vec!["network.read".to_owned()];
    let workflow = |continuous: bool| {
        let steps = json!([{ "name": "ask", "node": "test/ask@1" }]);
        let raw = json!({ "name": "look", "continuous": continuous, "steps": steps });
        serde_json::from_value(raw).unwrap()
    };
    let ask = Ask {
        contract,
        away: Arc::clone(away),
    };
    let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
    let traces: Arc<dyn TraceStore> = Arc::<SqlStore>::clone(store);
    let sql: Arc<dyn SqlGateway> = Arc::<SqlStore>::clone(store);
    let builder = EngineBuilder::new()
        .node(Arc::new(ask))
        .workflow(format!("workflows/{name}-always@1"), workflow(true))
        .workflow(format!("workflows/{name}-plain@1"), workflow(false));
    let builder = builder.journal(journal).trace_store(traces).sql(sql);
    builder.build().unwrap().0
}

async fn rows(store: &SqlStore, workflow: &str) -> (usize, usize) {
    let of = TraceQuery {
        workflow_id: Some(workflow.to_owned()),
        ..TraceQuery::default()
    };
    let history = store.query_runs(&of).await.unwrap().len();
    let sql = "SELECT COUNT(*) AS n FROM blok_runs WHERE workflow_id = $1";
    let statement = blok_engine::SqlStatement {
        sql: sql.to_owned(),
        params: vec![json!(workflow)],
        expect: None,
    };
    let found = store.run(&[statement]).await.unwrap();
    let runs = found[0].rows[0]["n"].as_u64().unwrap();
    (history, usize::try_from(runs).unwrap())
}

async fn passes(store: SqlStore, name: &str) {
    // Every run is kept (`BLOK_TRACE_RUNS_PER_SECOND=all`), but for what `continuous` says.
    store.keep_plain_runs(0);
    let (store, away) = (Arc::new(store), Arc::new(AtomicBool::new(false)));
    let engine = engine(&store, &away, name);
    for is_away in [false, true] {
        away.store(is_away, Ordering::SeqCst);
        for (pass, kind) in (0..10).flat_map(|n| [(n, "always"), (n, "plain")]) {
            // A route's caller, then a cron.
            let options = CallOptions {
                caller_waits: pass % 2 == 0,
                made_up: (pass % 2 == 1).then(MadeUp::default),
                ..CallOptions::default()
            };
            let id = format!("workflows/{name}-{kind}@1");
            let ended = engine.call_with_options(&id, json!({}), options).await;
            assert_eq!(ended.is_err(), is_away, "{ended:?}");
            if kind == "always" && is_away {
                // The error itself: no later try is promised.
                assert_eq!(ended.unwrap_err().code, "away");
            }
        }
    }
    let always = rows(&store, &format!("workflows/{name}-always@1")).await;
    // One that found nothing, one that failed; ten of each otherwise, the failed ones journaled.
    assert_eq!(always, (2, 0), "rows in the history, and in the journal");
    let plain = rows(&store, &format!("workflows/{name}-plain@1")).await;
    assert!(plain.0 >= 11 && plain.1 == 10, "{plain:?}");
}

#[tokio::test]
async fn continuous_passes_leave_no_row_each_on_sqlite() {
    passes(SqlStore::in_memory_sqlite().await.unwrap(), "look").await;
}

#[tokio::test]
async fn continuous_passes_leave_no_row_each_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("look-{}", std::process::id());
    passes(SqlStore::connect(&dsn).await.unwrap(), &name).await;
}
