//! Tags a run gets from its steps (BLOK-476): the run is found by them while it still works or
//! waits, a step in a block that rolled back gives none, a hidden name is never kept, and a run
//! without a journal has them in its history. In memory, on SQLite, and on Postgres when
//! `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{
    Engine, EngineBuilder, RunJournal, RunSearch, RunState, SignalTarget, SqlGateway, TraceStore,
};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

struct Bed {
    engine: Engine,
    traces: Arc<dyn TraceStore>,
    journal: Arc<dyn RunJournal>,
}

fn load(steps: &Value, tags: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "orders/ship", "version": "1.0.0", "tags": tags, "steps": steps
    }))
    .unwrap()
}

fn bed<S>(store: &Arc<S>, sql: Option<Arc<dyn SqlGateway>>, workflow: Workflow) -> Bed
where
    S: RunJournal + TraceStore + 'static,
{
    let journal = Arc::clone(store) as Arc<dyn RunJournal>;
    let traces = Arc::clone(store) as Arc<dyn TraceStore>;
    let mut builder = EngineBuilder::new()
        .journal(Arc::clone(&journal))
        .trace_store(Arc::clone(&traces))
        .redact_keys(["cpf"])
        .workflow("workflows/orders/ship@1", workflow);
    if let Some(sql) = sql {
        builder = builder.sql(sql);
    }
    let (engine, _) = builder.build().unwrap();
    Bed {
        engine,
        traces,
        journal,
    }
}

impl Bed {
    async fn found(&self, tag: &str, value: &str) -> Vec<(String, RunState)> {
        let search = RunSearch {
            tags: BTreeMap::from([(tag.to_owned(), value.to_owned())]),
            limit: 10,
            ..RunSearch::default()
        };
        let page = self.traces.search_runs(&search).await.unwrap();
        page.runs.into_iter().map(|r| (r.id, r.status)).collect()
    }
}

fn pick(name: &str, value: &Value) -> Value {
    json!({ "name": name, "node": "data/map@1", "inputs": { "value": value } })
}

/// The run waits after the step that says its order, and is found by it there.
async fn while_it_waits<S>(store: &Arc<S>, mark: &str)
where
    S: RunJournal + TraceStore + 'static,
{
    let order = pick(
        "order",
        &json!({ "id": "${request.body.id}", "cpf": "123" }),
    );
    let steps = json!([
        order,
        { "if": "${request.body.gift} == true", "name": "gift", "node": "data/map@1",
          "inputs": { "value": { "card": "red" } } },
        { "name": "paid", "wait": { "event": "paid" } }
    ]);
    let tags = json!({
        "order": "${order.value.id}", "from": "${request.body.from}", "cpf": "${order.value.cpf}",
        "who": "${order.value.cpf}", "gift": "${gift.value.card}", "both": "${order.value.id}/${paid.payload.by}"
    });
    let bed = bed(store, None, load(&steps, &tags));
    let id = format!("ord-{mark}");
    let input = json!({ "body": { "id": id, "from": "site", "gift": false } });
    let ran = bed.engine.call("workflows/orders/ship@1", input).await;
    assert_eq!(ran.unwrap_err().code, "workflow_suspended");
    let waiting = bed.found("order", &id).await;
    let [(run, RunState::Waiting)] = &waiting[..] else {
        panic!("{waiting:?}");
    };
    let run = run.clone();
    assert_eq!(bed.found("both", &format!("{id}/pix")).await, []);

    let target = SignalTarget::Run(run.clone());
    let paid = json!({ "by": "pix" });
    let sent = bed.journal.signal(&target, "paid", &paid, "s1", 1);
    sent.await.unwrap();
    bed.engine.resume_run(&run).await.unwrap();
    let ended = [(run.clone(), RunState::Completed)];
    assert_eq!(bed.found("both", &format!("{id}/pix")).await, ended);
    let search = RunSearch {
        run_ids: vec![run],
        limit: 1,
        ..RunSearch::default()
    };
    let page = bed.traces.search_runs(&search).await.unwrap();
    let tags: Vec<&str> = page.runs[0].facts.tags.keys().map(String::as_str).collect();
    assert_eq!(tags, ["both", "from", "order"], "no hidden or skipped one");
}

/// A run with no journal keeps them in its history, the one that failed later too.
async fn in_a_plain_run<S>(store: &Arc<S>, mark: &str)
where
    S: RunJournal + TraceStore + 'static,
{
    let steps = json!([
        pick("order", &json!({ "id": "${request.body.id}" })),
        { "fail": "sold_out" }
    ]);
    let bed = bed(
        store,
        None,
        load(&steps, &json!({ "order": "${order.value.id}" })),
    );
    let id = format!("plain-{mark}");
    let input = json!({ "body": { "id": id } });
    let ran = bed.engine.call("workflows/orders/ship@1", input).await;
    assert_eq!(ran.unwrap_err().code, "sold_out");
    let found = bed.found("order", &id).await;
    assert!(matches!(&found[..], [(_, RunState::Failed)]), "{found:?}");
}

/// What a block rolled back never was, so it names no run.
async fn not_from_a_block_undone(store: &Arc<SqlStore>, mark: &str) {
    let id = format!("undone-{mark}");
    for (then_fail, runs) in [(true, 0), (false, 1)] {
        let mut inside = vec![pick("order", &json!({ "id": "${request.body.id}" }))];
        if then_fail {
            inside.push(json!({ "fail": "sold_out" }));
        }
        let steps = json!([{ "transaction": "sale", "steps": inside }]);
        let sql = Arc::clone(store) as Arc<dyn SqlGateway>;
        let workflow = load(&steps, &json!({ "order": "${order.value.id}" }));
        let bed = bed(store, Some(sql), workflow);
        let input = json!({ "body": { "id": id } });
        let ran = bed.engine.call("workflows/orders/ship@1", input).await;
        assert_eq!(ran.is_err(), then_fail, "{ran:?}");
        assert_eq!(bed.found("order", &id).await.len(), runs);
    }
}

#[tokio::test]
async fn a_step_names_its_run_in_memory() {
    let store = Arc::new(MemoryStore::new());
    while_it_waits(&store, "m").await;
    in_a_plain_run(&store, "m").await;
}

#[tokio::test]
async fn a_step_names_its_run_on_sqlite() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    while_it_waits(&store, "s").await;
    in_a_plain_run(&store, "s").await;
    not_from_a_block_undone(&store, "s").await;
}

#[tokio::test]
async fn a_step_names_its_run_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let mark = format!("{}", std::process::id());
    while_it_waits(&store, &mark).await;
    in_a_plain_run(&store, &mark).await;
    not_from_a_block_undone(&store, &mark).await;
}
