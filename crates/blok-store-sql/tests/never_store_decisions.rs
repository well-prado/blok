//! BLOK-750 (ADR 0083): a step with `neverStore` that only reads runs again when its run is tried
//! again, and by then the run itself may have changed what it reads. The run goes on the way it had
//! gone, or fails where it would need what it read the first time (`never_store_orders.rs` has every
//! order of steps; here are the ways to decide). On `SQLite`
//! and on Postgres (`BLOK_TEST_POSTGRES_URL`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// Orders outside the database, which the run changes.
#[derive(Clone, Default)]
struct Shop {
    pending: Arc<Mutex<Vec<&'static str>>>,
    mailed: Arc<Mutex<String>>,
    /// The orders whose first mail was refused already.
    refused: Arc<Mutex<BTreeSet<String>>>,
    /// The process dies in that first mail, instead of hearing that it failed.
    dies: bool,
    died: Arc<Notify>,
}

struct ShopNode(NodeContract, Shop);

#[async_trait]
impl NodeHandler for ShopNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _: &NodeContext) -> Result<Value, BlokError> {
        let (id, shop) = (input["id"].as_str().unwrap_or("b"), &self.1);
        let take = || shop.pending.lock().unwrap().retain(|known| *known != id);
        match self.0.id.as_str() {
            "shop/found@1" => {
                let ids = shop.pending.lock().unwrap().clone();
                let state = if ids.contains(&"b") {
                    "pending"
                } else {
                    "sent"
                };
                return Ok(json!({ "state": state, "last": ids.last(), "ids": ids }));
            }
            // What the run does changes nothing here.
            "shop/all@1" => return Ok(json!({ "ids": ["a", "b", "c"] })),
            "shop/take@1" => take(),
            // The provider is away the first time it is asked about `b`, or `c` once it is alone.
            _ => {
                let fails = id == "b" || input["hard"] == json!(true) && id == "c";
                if fails && shop.refused.lock().unwrap().insert(id.to_owned()) {
                    if shop.dies {
                        shop.died.notify_one();
                        std::future::pending::<()>().await;
                    }
                    let away = BlokError::new("away", "No.", id, ErrorCategory::Dependency);
                    return Err(away.with_retryable(true));
                }
                shop.mailed.lock().unwrap().push_str(id);
                take();
            }
        }
        Ok(json!({ "ok": true }))
    }
}

fn engine(
    store: &Arc<SqlStore>,
    shop: &Shop,
    clock: &Arc<FixedClock>,
    id: &str,
    steps: &Value,
) -> Engine {
    let node = |id: &str, effect: &str| {
        let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
        contract.effects = vec![effect.to_owned()];
        Arc::new(ShopNode(contract, shop.clone()))
    };
    let found = json!({ "name": "found", "node": "shop/found@1", "neverStore": true });
    let mut all = vec![found];
    all.extend(steps.as_array().unwrap().clone());
    let both = json!([
        { "name": "take", "node": "shop/take@1", "inputs": { "id": "${request.body.id}" } },
        { "name": "mail", "node": "shop/mail@1", "inputs": { "id": "${request.body.id}" } }
    ]);
    let decides =
        json!([{ "conditions": [{ "if": "${request.body.state} == 'pending'", "steps": both }] }]);
    let workflow = |steps: Value| {
        let raw = json!({ "name": "w", "steps": steps, "result": { "ok": true } });
        serde_json::from_value(raw).unwrap()
    };
    let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
    let clock: Arc<dyn Clock> = Arc::<FixedClock>::clone(clock);
    let builder = EngineBuilder::new()
        .node(node("shop/found@1", "db.read"))
        .node(node("shop/all@1", "db.read"))
        .node(node("shop/take@1", "stock"))
        .node(node("shop/mail@1", "mail"))
        .workflow(id, workflow(json!(all)))
        .workflow("workflows/both@1", workflow(both))
        .workflow("workflows/decides@1", workflow(decides));
    builder.clock(clock).journal(journal).build().unwrap().0
}

/// Runs `steps` after the read until the run ends, a new process taking each try after a passing
/// error. What was mailed, in order, and how the run ended.
async fn tried(
    store: &Arc<SqlStore>,
    (kind, dies): (&str, bool),
    steps: Value,
) -> (String, String) {
    let shop = Shop {
        dies,
        ..Shop::default()
    };
    let run_id = &format!("{kind}-{dies}");
    *shop.pending.lock().unwrap() = vec!["a", "b", "c"];
    let clock = Arc::new(FixedClock::new(1_000_000));
    let id = format!("workflows/{kind}@1");
    let options = CallOptions {
        run_id: Some(run_id.clone()),
        ..CallOptions::default()
    };
    let first = engine(store, &shop, &clock, &id, &steps);
    let call = first.call_with_options(&id, json!({}), options);
    // Dropped where it waits, as a process that dies there.
    tokio::select! {
        ended = call => assert_eq!(ended.unwrap_err().code, "run_retrying", "{kind}"),
        () = shop.died.notified() => {}
    }
    let mut run = store.get_run(run_id).await.unwrap().unwrap();
    let mut tries = 0;
    while !run.status.has_ended() {
        clock.advance_ms(3_600_000);
        let next = engine(store, &shop, &clock, &id, &steps);
        let again = tokio::select! {
            ended = next.resume_run(run_id) => Some(ended),
            () = shop.died.notified() => None,
        };
        tries += 1;
        run = store.get_run(run_id).await.unwrap().unwrap();
        assert!(tries < 10, "{kind} never ends: {again:?} {run:?}");
    }
    let mailed = shop.mailed.lock().unwrap().clone();
    let status = run.status.as_str().to_owned();
    (mailed, run.error.unwrap_or(status))
}

/// One run after the other: each decides once, then goes on after a passing error, or after its
/// process died in the middle of a step.
#[allow(clippy::too_many_lines)] // a table of workflows
async fn holds(store: SqlStore) {
    let store = Arc::new(store);
    let is = |state: &str| format!("${{found.state}} == '{state}'");
    let take = json!({ "name": "take", "node": "shop/take@1" });
    let mail = json!({ "name": "mail", "node": "shop/mail@1" });
    let of_item = |more: Value| {
        let mut step = json!({ "name": "mail", "node": "shop/mail@1", "each": "${found.ids}",
            "inputs": { "id": "${item}" } });
        step.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        json!([step])
    };
    let of_all = |more: Value| {
        let all = json!({ "name": "all", "node": "shop/all@1", "neverStore": true });
        let mut each = of_item(more)[0].clone();
        each["each"] = json!("${all.ids}");
        json!([all, each])
    };
    let calls = |node: &str, more: Value| {
        let mut step = json!({ "name": "call", "node": node });
        step.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        step
    };
    let in_block =
        |steps: Value| json!([{ "conditions": [{ "if": is("pending"), "steps": steps }] }]);
    let completed = [
        ("if", in_block(json!([take, mail])), "b"),
        (
            "switch",
            json!([{ "conditions": [
            { "if": is("gone"), "steps": [{ "fail": "gone" }] },
            { "if": is("sent"), "steps": [{ "fail": "sent" }] },
            { "else": [take, mail] }] }]),
            "b",
        ),
        (
            "fail",
            json!([{ "fail": "sent", "if": is("sent") }, take, mail]),
            "b",
        ),
        (
            "own-if",
            json!([{ "name": "one", "node": "shop/take@1", "if": is("pending") },
            { "name": "mail", "node": "shop/mail@1" }]),
            "b",
        ),
        (
            "nested",
            in_block(json!([
            { "conditions": [{ "if": is("sent"), "steps": [] }, { "else": [take, mail] }] }])),
            "b",
        ),
        ("each-stable", of_all(json!({})), "abc"),
        (
            "until-stable",
            of_all(json!({ "until": "${item} == 'c'" })),
            "abc",
        ),
    ];
    for (kind, steps, want) in completed {
        for dies in [false, true] {
            let got = tried(&store, (kind, dies), steps.clone()).await;
            let want = (want.to_owned(), "completed".to_owned());
            assert_eq!(got, want, "{kind}, dies: {dies}");
        }
    }
    // These still need what is gone. The run says so: it does not pass `b` by, nor mail another in
    // its place, nor any twice.
    let given = json!({ "inputs": { "state": "${found.state}", "id": "b" } });
    let of_each = json!({ "each": "${found.ids}", "inputs": { "id": "${item}" } });
    let until = json!({ "until": "${item} == ${found.last}" });
    let refused = [
        ("called", json!([calls("workflows/decides@1", given)]), ""),
        ("each", of_item(json!({})), "a"),
        ("until", of_item(until), "a"),
        (
            "each-called",
            json!([calls("workflows/both@1", of_each)]),
            "a",
        ),
    ];
    for (kind, steps, want) in refused {
        for dies in [false, true] {
            let (mailed, end) = tried(&store, (kind, dies), steps.clone()).await;
            assert_eq!(mailed, want, "{kind}, dies: {dies}: {end}");
            assert!(end.starts_with("[output_not_kept]"), "{kind}: {end}");
        }
    }
    let at_once = of_item(json!({ "concurrency": 3 }));
    for dies in [false, true] {
        let (mailed, end) = tried(&store, ("each-at-once", dies), at_once.clone()).await;
        let mut sorted: Vec<char> = mailed.chars().collect();
        sorted.sort_unstable();
        // When it dies before any went out, the list is still what it was.
        let whole = end == "completed" && sorted == ['a', 'b', 'c'];
        let once = sorted.windows(2).all(|two| two[0] != two[1]);
        let says = end.starts_with("[output_not_kept]") && once;
        assert!(whole || says, "{mailed}: {end}");
    }
    // Nothing is left to test a guess against once the runs ended.
    for run in ["if-false", "each-stable-true", "each-true"] {
        let rows = store.finished_steps(run, u64::MAX).await.unwrap();
        let of_reads: Vec<_> = rows
            .iter()
            .filter(|(key, _)| key == "~key" || key.ends_with("~read"))
            .collect();
        assert!(of_reads.len() >= 2, "{run}: {rows:?}");
        assert!(
            of_reads.iter().all(|(_, value)| value == "[REDACTED]"),
            "{rows:?}"
        );
    }
}

#[tokio::test]
async fn a_run_goes_on_the_way_it_had_gone_on_sqlite() {
    holds(SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test]
async fn a_run_goes_on_the_way_it_had_gone_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let name = format!("decisions_{now}");
    let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
    holds(SqlStore::connect(scratch.url()).await.unwrap()).await;
}
