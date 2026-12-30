//! BLOK-750 (ADR 0083): a step with `neverStore` that only reads runs again when its run is tried
//! again, and by then the run itself may have changed what it reads. The run goes on the way it had
//! gone, or fails where it would need what it read the first time (`never_store_orders.rs` has every
//! order of steps; here are the ways to decide). On `SQLite`
//! and on Postgres (`BLOK_TEST_POSTGRES_URL`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, MemorySecretStore, NodeContext,
    NodeHandler, RunJournal, RunStatus, SignalTarget,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// How a run ends that lost a value it needs.
const LOST: &str = "[output_not_kept]";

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
    /// How often `shop/flaky@1` was asked, and up to which time it fails, the first one aside.
    asked: Arc<AtomicU32>,
    flaky_until: u32,
    /// The first read stores what it returned, as without the option.
    stores: bool,
    /// The steps of `workflows/child@1`, on an engine that takes workflows `check` refuses, as the plan
    /// of a run that began before it did.
    child: Option<Value>,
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
                let (hours, at) = if state == "pending" {
                    ("1h", "1970-01-01T01:00:00Z")
                } else {
                    ("2h", "1970-01-01T02:00:00Z")
                };
                return Ok(json!({ "state": state, "last": ids.last(), "ids": ids,
                    "hours": hours, "at": at }));
            }
            // What the run does changes nothing here.
            "shop/all@1" => return Ok(json!({ "ids": ["a", "b", "c"] })),
            "shop/flaky@1" => {
                let asked = shop.asked.fetch_add(1, Ordering::SeqCst) + 1;
                if asked > 1 && asked <= shop.flaky_until {
                    let away = BlokError::new("away", "No.", "flaky", ErrorCategory::Dependency);
                    return Err(away.with_retryable(true));
                }
                return Ok(json!({ "state": "pending" }));
            }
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
    let found = json!({ "name": "found", "node": "shop/found@1", "neverStore": !shop.stores });
    let mut all = vec![found];
    all.extend(steps.as_array().unwrap().clone());
    let both = json!([
        { "name": "take", "node": "shop/take@1", "inputs": { "id": "${request.body.id}" } },
        { "name": "mail", "node": "shop/mail@1", "inputs": { "id": "${request.body.id}" } }
    ]);
    let decides =
        json!([{ "conditions": [{ "if": "${request.body.state} == 'pending'", "steps": both }] }]);
    let inner = json!([
        { "name": "own", "node": "shop/all@1", "neverStore": true },
        { "name": "mail", "node": "shop/mail@1", "each": "${own.ids}", "inputs": { "id": "${item}" } }
    ]);
    let workflow = |steps: Value| {
        let raw = json!({ "name": "w", "steps": steps, "result": { "ok": true } });
        serde_json::from_value(raw).unwrap()
    };
    let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
    let clock: Arc<dyn Clock> = Arc::<FixedClock>::clone(clock);
    let mut secrets = MemorySecretStore::new();
    let secret = [("secret".to_owned(), "of the tests".to_owned())];
    secrets.insert("signs".to_owned(), secret.into_iter().collect());
    let builder = EngineBuilder::new()
        .secrets(Arc::new(secrets))
        .node(node("shop/found@1", "db.read"))
        .node(node("shop/all@1", "db.read"))
        .node(node("shop/flaky@1", "db.read"))
        .node(node("shop/take@1", "stock"))
        .node(node("shop/mail@1", "mail"))
        .workflow(id, workflow(json!(all)))
        .workflow("workflows/both@1", workflow(both))
        .workflow("workflows/decides@1", workflow(decides))
        .workflow("workflows/inner@1", workflow(inner))
        .workflow("workflows/loses@1", workflow(loses(&json!({}))))
        .workflow("workflows/renames@1", workflow(loses(&renamed())));
    let builder = match &shop.child {
        Some(steps) => builder
            .workflow("workflows/child@1", workflow(steps.clone()))
            .only_to_show(Vec::new()),
        None => builder,
    };
    builder.clock(clock).journal(journal).build().unwrap().0
}

/// Takes `b` from what it read, is refused its mail once, and by the next try has lost the list the
/// last mail needs, which has `more`.
fn loses(more: &Value) -> Value {
    let mut last =
        json!({ "name": "last", "node": "shop/mail@1", "inputs": { "id": "${own.last}" } });
    last.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    json!([
        { "name": "own", "node": "shop/found@1", "neverStore": true },
        { "name": "take", "node": "shop/take@1" },
        { "name": "mail", "node": "shop/mail@1" },
        last
    ])
}

/// Its failure becomes another before anybody hears of it.
fn renamed() -> Value {
    json!({ "onError": [{ "fail": "renamed" }] })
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
    tried_in(store, &shop, kind, steps).await
}

async fn tried_in(
    store: &Arc<SqlStore>,
    shop: &Shop,
    kind: &str,
    steps: Value,
) -> (String, String) {
    let dies = shop.dies;
    let run_id = &format!("{kind}-{dies}");
    *shop.pending.lock().unwrap() = vec!["a", "b", "c"];
    let clock = Arc::new(FixedClock::new(1_000_000));
    let id = format!("workflows/{kind}@1");
    let options = CallOptions {
        run_id: Some(run_id.clone()),
        ..CallOptions::default()
    };
    let first = engine(store, shop, &clock, &id, &steps);
    let call = first.call_with_options(&id, json!({}), options);
    // Dropped where it waits, as a process that dies there.
    tokio::select! {
        ended = call => {
            let code = ended.unwrap_err().code;
            assert!(["run_retrying", "workflow_suspended"].contains(&code.as_str()), "{kind}: {code}");
        }
        () = shop.died.notified() => {}
    }
    let mut run = store.get_run(run_id).await.unwrap().unwrap();
    let mut tries = 0;
    while !run.status.has_ended() && run.status != RunStatus::Stuck {
        clock.advance_ms(3_600_000);
        let next = engine(store, shop, &clock, &id, &steps);
        if shop.child.is_some() {
            // What it waited for by what it read first.
            let target = SignalTarget::Run(run_id.clone());
            let payload = json!({});
            let told = next.signal(&target, "go-pending", &payload, Some("one"));
            told.await.unwrap();
        }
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
        (
            "each-in-each",
            json!([
                { "name": "all", "node": "shop/all@1", "neverStore": true },
                calls("workflows/inner@1", json!({ "each": "${all.ids}" }))
            ]),
            "abcabcabc",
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

/// A read that fails when it is asked again is tried as any step is, before it counts as gone; and
/// no `catch` takes a failure it did not have the first time.
async fn reads_again(store: SqlStore) {
    let store = Arc::new(store);
    let flaky = |more: Value| {
        let mut read = json!({ "name": "flaky", "node": "shop/flaky@1", "neverStore": true });
        read.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let mail =
            |name: &str| json!({ "name": name, "node": "shop/mail@1", "inputs": { "id": name } });
        let decided = json!({ "conditions": [
            { "if": "${flaky.state} == 'pending'", "steps": [mail("c")] }] });
        json!([read, mail("b"), decided])
    };
    let caught = json!({ "catch": { "as": "no" } });
    for (kind, until, more, want, end) in [
        ("back-soon", 3, json!({}), "bc", "completed"),
        ("back-soon-caught", 3, caught.clone(), "bc", "completed"),
        ("never-back", 100, json!({}), "b", "[output_not_kept]"),
        ("never-back-caught", 100, caught, "b", "[output_not_kept]"),
        (
            "no-retries",
            3,
            json!({ "retries": 0 }),
            "b",
            "[output_not_kept]",
        ),
    ] {
        let shop = Shop {
            flaky_until: until,
            ..Shop::default()
        };
        let steps = if kind.ends_with("caught") {
            // What is caught may be read by nobody before it is known that it was not.
            let mut steps = flaky(more);
            steps[2]["conditions"][0]["if"] = json!("${no} == null && ${flaky.state} == 'pending'");
            steps
        } else {
            flaky(more)
        };
        let (mailed, ended) = tried_in(&store, &shop, kind, steps).await;
        assert!(ended.starts_with(end), "{kind}: {ended}");
        assert_eq!(mailed, want, "{kind}: {ended}");
        if end != "completed" {
            // It says what happened and what to do, and nothing of the value.
            let why = "could not be read again: \"away\" at";
            assert!(ended.contains(why), "{ended}");
            assert!(
                ended.contains("repeats what its steps did outside"),
                "{ended}"
            );
            assert!(
                !ended.contains("'pending'") || ended.contains("${flaky.state}"),
                "{ended}"
            );
            let clock = Arc::new(FixedClock::new(1_000_000_000));
            let again = engine(&store, &shop, &clock, "workflows/x@1", &json!([]));
            let again = again
                .resume_run(&format!("{kind}-false"))
                .await
                .unwrap_err();
            assert_eq!(again.code, "run_not_resumable");
            assert!(again.message.contains("blokctl rerun"), "{again}");
            assert!(!again.message.contains("secret"), "{again}");
        }
    }
}

/// Nobody takes the loss of a value as data and goes on: the last mail is not sent, and `after` is not
/// reached.
async fn nobody_goes_on(store: SqlStore) {
    let store = Arc::new(store);
    let after = json!({ "name": "after", "node": "shop/mail@1", "inputs": { "id": "z" } });
    let with = |more: Value| {
        let mut steps = loses(&more);
        steps.as_array_mut().unwrap().push(after.clone());
        steps
    };
    let calls =
        |node: &str, catch: Value| json!([{ "name": "call", "node": node, "catch": catch }, after]);
    let items = json!({ "each": "${own.ids}", "inputs": { "id": "${item}" }, "catch": { "as": "no", "items": true } });
    let beside = json!([{ "parallel": [
        { "name": "call", "node": "workflows/loses@1", "catch": { "as": "no" } },
        { "name": "z", "node": "shop/take@1" }] }, after]);
    let any = json!({ "as": "no" });
    let cases = [
        ("caught", with(json!({ "catch": any }))),
        ("caught-items", with(items)),
        (
            "caught-told",
            with(json!({ "catch": any, "onError": [{ "fail": "renamed" }] })),
        ),
        ("told", with(renamed())),
        ("called", calls("workflows/loses@1", any.clone())),
        ("renamed", calls("workflows/renames@1", any)),
        ("beside", beside),
    ];
    for (kind, steps) in cases {
        for dies in [false, true] {
            let kind = format!("on-{kind}");
            let (mailed, end) = tried(&store, (&kind, dies), steps.clone()).await;
            assert_eq!(mailed, "b", "{kind}, dies: {dies}: {end}");
            assert!(end.starts_with("[output_not_kept]"), "{kind}: {end}");
            assert!(end.contains("it changed since"), "{kind}: {end}");
            // It asked for its value before it said that it starts.
            let events = store.list_events(&format!("{kind}-{dies}")).await.unwrap();
            let last = events.iter().find(|event| event.step_key.contains("last"));
            assert!(last.is_none(), "{kind}: {last:?}");
        }
    }
}

/// A step of BLOK's own that refuses `found.state` as it was the first time, `pending`, and is reached
/// once that is gone: its step takes only what is valid.
fn real_gates() -> [Value; 3] {
    let valid = json!({ "type": "object", "properties": { "valid": { "const": true } } });
    let gate = |node: &str, inputs: Value| json!({ "name": "gate", "node": node, "inputs": inputs, "output": valid });
    let mut token = gate("jwt/verify@1", json!({ "token": "${found.state}" }));
    let hook = json!({ "payload": "{}", "scheme": "hmac", "signature": "${found.state}" });
    let mut hook = gate("webhook/verify@1", hook);
    token["connect"] = json!({ "key": "signs" });
    hook["connect"] = json!({ "key": "signs" });
    let schema = json!({ "value": "${found.state}", "schema": { "enum": ["sent"] } });
    [token, hook, gate("validate/schema@1", schema)]
}

/// A step with no effect may be there to refuse. What it would have barred does not happen because
/// the value it was to look at is gone, whoever hears of it, and whether its own output is stored.
async fn no_gate_is_passed_by(store: SqlStore) {
    let store = Arc::new(store);
    let (take, mail) = (
        json!({ "name": "take", "node": "shop/take@1" }),
        json!({ "name": "mail", "node": "shop/mail@1" }),
    );
    let last = json!({ "name": "last", "node": "shop/mail@1", "inputs": { "id": "z" } });
    let more = [
        ("alone", json!({})),
        ("held", json!({ "neverStore": true })),
        ("each", json!({ "each": "${found.ids}" })),
        ("told", json!({ "onError": [{ "fail": "renamed" }] })),
        ("caught", json!({ "catch": { "as": "no" } })),
        (
            "coded",
            json!({ "catch": { "as": "no", "codes": ["invalid_output"] } }),
        ),
        (
            "items",
            json!({ "each": "${found.ids}", "catch": { "as": "no", "items": true } }),
        ),
    ];
    for (gate, (how, more)) in real_gates()
        .iter()
        .flat_map(|gate| more.iter().map(move |m| (gate, m)))
    {
        let mut gate = gate.clone();
        let more = more.as_object().unwrap().clone();
        gate.as_object_mut().unwrap().extend(more);
        let node = gate["node"]
            .as_str()
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let steps = json!([take, mail, gate, last]);
        let goes_on = ["caught", "coded", "items"].contains(how);
        for (stores, dies) in [(true, false), (true, true), (false, false), (false, true)] {
            let shop = Shop {
                dies,
                stores,
                ..Shop::default()
            };
            let kind = format!("{node}-{how}-{stores}");
            let (mailed, end) = tried_in(&store, &shop, &kind, steps.clone()).await;
            let want = match (stores, goes_on, *how) {
                (true, true, _) => ("bz", "completed"),
                (true, _, "told") => ("b", "[renamed]"),
                (true, ..) => ("b", "[invalid_output]"),
                (false, ..) => ("b", "[output_not_kept]"),
            };
            assert!(
                mailed == want.0 && end.starts_with(want.1),
                "{kind}, dies: {dies}: {mailed}, {end}"
            );
        }
    }
}

/// One that had let the value pass before it was lost has ended: the run goes on.
async fn a_gate_that_had_ended_stands(store: SqlStore) {
    let store = Arc::new(store);
    let mail = |name: &str, id: &str| json!({ "name": name, "node": "shop/mail@1", "inputs": { "id": id } });
    let take = json!({ "name": "take", "node": "shop/take@1" });
    let (mail, last) = (mail("mail", "b"), mail("last", "z"));
    for held in [false, true] {
        let gate = json!({ "name": "gate", "node": "validate/schema@1", "neverStore": held,
            "inputs": { "value": "${found.state}", "schema": { "enum": ["pending"] } } });
        for dies in [false, true] {
            let steps = json!([gate, take, mail, last]);
            let kind = format!("passed-{held}");
            let ended = tried(&store, (&kind, dies), steps).await;
            assert_eq!(
                ended,
                ("bz".to_owned(), "completed".to_owned()),
                "{kind}, dies: {dies}"
            );
        }
    }
}

fn undone(name: &str, reads: &str) -> Value {
    json!([{ "name": name, "node": "shop/mail@1", "inputs": { "id": reads } }])
}

/// A step that would only pass on what is gone ends the run there: `made`, whose `undo` would need it,
/// is never made, and nothing is left to undo by hand.
async fn a_loss_is_passed_to_nobody(store: SqlStore) {
    let store = Arc::new(store);
    let steps = json!([
        { "name": "first", "node": "shop/take@1", "undo": undone("back", "u") },
        { "name": "mail", "node": "shop/mail@1" },
        { "name": "copy", "node": "shop/all@1", "inputs": { "id": "${found.last}" } },
        { "name": "made", "node": "shop/take@1", "undo": undone("unmade", "${copy.ids.0}") },
        { "fail": "no" }
    ]);
    for dies in [false, true] {
        let (mailed, end) = tried(&store, ("passes", dies), steps.clone()).await;
        assert_eq!(mailed, "bu", "the first one is undone: {end}");
        assert!(end.starts_with("[output_not_kept]"), "{end}");
        assert!(
            end.contains("Step \"copy\"") && !end.contains("not undone"),
            "{end}"
        );
        assert!(end.contains("blokctl rerun"), "{end}");
    }
}

/// A step whose failure is taken as data, its text stored nowhere.
fn told_nothing() -> Value {
    json!({ "name": "bad", "node": "validate/schema@1", "neverStore": true, "catch": { "as": "no" },
        "inputs": { "value": 1, "schema": { "nope": 1 } } })
}

fn mails(name: &str, id: &str) -> Value {
    json!({ "name": name, "node": "shop/mail@1", "inputs": { "id": id } })
}

/// The text of an error with `neverStore` is not there when the run goes on: its code is.
async fn the_text_of_an_error_is_gone_too(store: SqlStore) {
    let store = Arc::new(store);
    let last = |id: &str| {
        let mut last = mails("last", id);
        last["if"] = json!("${no} != null");
        last
    };
    let mut caught = last("${no.message}");
    caught["catch"] = json!({ "as": "again" });
    let mut asks = last("z");
    asks["if"] = json!("${no} != null && ${no.message} != 'x'");
    let fail = json!({ "fail": "told", "if": "${no} != null", "message": "${no.message}" });
    for (kind, last, want, end) in [
        ("text", last("${no.message}"), "b", LOST),
        ("caught", caught, "b", LOST),
        ("inside", last("it was ${no.message}"), "b", LOST),
        ("if", asks, "b", LOST),
        ("whole", last("${no}"), "b", LOST),
        ("fail", fail, "b", LOST),
        ("code", last("${no.code}"), "binvalid_schema", "completed"),
    ] {
        for dies in [false, true] {
            let steps = json!([told_nothing(), mails("mail", "b"), last]);
            let (mailed, ended) = tried(&store, (&format!("text-{kind}"), dies), steps).await;
            assert!(
                mailed == want && ended.starts_with(end),
                "{kind}, dies: {dies}: {mailed}, {ended}"
            );
        }
    }
    // The `onError` beside a `catch`, cut short before it was over.
    for (kind, reads, want, end) in [
        ("told", "${error.message}", "b", LOST),
        ("told-code", "${error.code}", "binvalid_schema", "completed"),
    ] {
        for dies in [false, true] {
            let mut bad = told_nothing();
            bad["onError"] = json!([mails("mail", "b"), mails("tell", reads)]);
            let (mailed, ended) = tried(&store, (kind, dies), json!([bad])).await;
            assert!(
                mailed == want && ended.starts_with(end),
                "{kind}, dies: {dies}: {mailed}, {ended}"
            );
        }
    }
}

/// An `undo` that needs the text of an error, which is gone. The run is `stuck`, and says which step is
/// not undone, and not to run it all again.
async fn says_what_is_not_undone(store: SqlStore) {
    let store = Arc::new(store);
    let mut unmade = undone("unmade", "${no.message}");
    unmade[0]["if"] = json!("${no} != null");
    let made = json!({ "name": "made", "node": "shop/take@1", "undo": unmade });
    let first = json!({ "name": "first", "node": "shop/take@1", "undo": undone("back", "u") });
    for (kind, more, code) in [
        ("undo", json!({ "fail": "no" }), "[no]"),
        (
            "undo-lost",
            mails("last", "${found.state}"),
            "[output_not_kept]",
        ),
    ] {
        for dies in [false, true] {
            let steps = json!([told_nothing(), made, first, mails("mail", "b"), more]);
            // `check` refuses such an `undo`: this is the plan of a run that began before it did.
            let child = Some(json!([first]));
            let shop = Shop {
                dies,
                child,
                ..Shop::default()
            };
            let (mailed, end) = tried_in(&store, &shop, kind, steps).await;
            assert_eq!(mailed, "bu", "the other one is undone: {end}");
            assert!(end.starts_with(code), "{end}");
            assert!(end.contains("not undone: \"made\"."), "{end}");
            assert!(
                end.contains("by hand") && !end.contains("blokctl rerun"),
                "{end}"
            );
        }
    }
}

/// A `wait` is a step too. `check` refuses one that reads a marked step, and a run whose plan is from
/// before it did ends there: not `completed` without what follows, not for a wrong reason, and not never.
#[allow(clippy::too_many_lines)] // a table of waits
async fn a_wait_needs_what_it_reads(store: SqlStore) {
    let store = Arc::new(store);
    let take = json!({ "name": "take", "node": "shop/take@1" });
    let (mail, sent) = (mails("mail", "b"), mails("sent", "z"));
    let own = |held: bool| json!({ "name": "own", "node": "shop/found@1", "neverStore": held });
    // How each ends when the value is lost once it was reached: a time is known from then on.
    let waits = [
        ("event", json!({ "event": "go-${own.state}" }), LOST),
        ("whole", json!({ "event": "go-${own}" }), LOST),
        ("for", json!({ "for": "${own.hours}" }), "completed"),
        ("until", json!({ "until": "${own.at}" }), "completed"),
        (
            "timeout",
            json!({ "event": "no", "timeout": "${own.hours}", "onTimeout": "continue" }),
            "completed",
        ),
    ];
    // Who has `neverStore`: the step that calls the workflow, the read in it, or nobody.
    let marks = [
        ("call", true, false),
        ("read", false, true),
        ("none", false, false),
    ];
    for (what, wait, reached) in &waits {
        let wait = json!({ "name": "wait", "wait": wait });
        for (mark, called, read) in marks {
            if mark == "none" && *what == "whole" {
                continue;
            }
            for (before, caught, dies) in [
                (true, false, false),
                (true, false, true),
                (true, true, false),
                (true, true, true),
                (false, false, false),
                (false, true, false),
            ] {
                let steps = if before {
                    json!([own(read), take, mail, wait, sent])
                } else {
                    json!([own(read), take, wait, sent])
                };
                let mut call =
                    json!({ "name": "call", "node": "workflows/child@1", "neverStore": called });
                if caught {
                    call["catch"] = json!({ "as": "no" });
                }
                let shop = Shop {
                    dies,
                    child: Some(steps),
                    ..Shop::default()
                };
                let kind = format!("wait-{what}-{mark}-{before}-{caught}");
                let (mailed, end) = tried_in(&store, &shop, &kind, json!([call])).await;
                let ends = match (mark, before) {
                    ("none", _) => "completed",
                    (_, true) => LOST,
                    (_, false) => reached,
                };
                let all = format!(
                    "{}{}",
                    if before { "b" } else { "" },
                    if ends == LOST { "" } else { "z" }
                );
                assert!(
                    mailed == all && end.starts_with(ends),
                    "{kind}, dies: {dies}: {mailed}, {end}"
                );
                assert!(
                    ends != LOST || end.contains("Wait \"call:wait\" needs"),
                    "{kind}: {end}"
                );
            }
        }
    }
    // One that is over stands: the signal it took is known by the wait, not by the name.
    let wait = json!({ "name": "wait", "wait": { "event": "go-${own.state}" } });
    let call = json!({ "name": "call", "node": "workflows/child@1", "neverStore": true });
    for dies in [false, true] {
        let child = Some(json!([own(false), wait, take, mail, sent]));
        let shop = Shop {
            dies,
            child,
            ..Shop::default()
        };
        let ended = tried_in(&store, &shop, "wait-over", json!([call])).await;
        assert_eq!(
            ended,
            ("bz".to_owned(), "completed".to_owned()),
            "dies: {dies}"
        );
    }
}

/// A child run that lost a value, and a parent that takes its failure as data.
async fn no_parent_run_takes_it(store: SqlStore) {
    let store = Arc::new(store);
    let shop = Shop::default();
    *shop.pending.lock().unwrap() = vec!["a", "b", "c"];
    let clock = Arc::new(FixedClock::new(1_000_000));
    let steps = json!([
        { "name": "go", "node": "run/start@1", "catch": { "as": "no" }, "inputs": { "workflow": "workflows/loses@1" } },
        { "name": "after", "node": "shop/mail@1", "inputs": { "id": "z" } }
    ]);
    let id = "workflows/starts@1";
    let options = CallOptions {
        run_id: Some("starts".to_owned()),
        ..CallOptions::default()
    };
    let engine = engine(&store, &shop, &clock, id, &steps);
    let _ = engine.call_with_options(id, json!({}), options).await;
    for _ in 0..8 {
        clock.advance_ms(3_600_000);
        for run in engine.claim_runs(8).await.unwrap() {
            let _ = engine.run_claimed(run).await;
        }
    }
    let end = store.get_run("starts").await.unwrap().unwrap();
    let error = end.error.unwrap_or_default();
    assert_eq!(end.status, RunStatus::Failed, "{error}");
    assert!(error.starts_with("[output_not_kept]"), "{error}");
    assert!(error.contains("starts:go"), "{error}");
    assert_eq!(*shop.mailed.lock().unwrap(), "b");
}

#[tokio::test]
async fn a_run_goes_on_the_way_it_had_gone_on_sqlite() {
    holds(SqlStore::in_memory_sqlite().await.unwrap()).await;
    reads_again(SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test]
async fn nobody_takes_a_lost_value_as_data_on_sqlite() {
    nobody_goes_on(SqlStore::in_memory_sqlite().await.unwrap()).await;
    no_gate_is_passed_by(SqlStore::in_memory_sqlite().await.unwrap()).await;
    a_gate_that_had_ended_stands(SqlStore::in_memory_sqlite().await.unwrap()).await;
    a_loss_is_passed_to_nobody(SqlStore::in_memory_sqlite().await.unwrap()).await;
    says_what_is_not_undone(SqlStore::in_memory_sqlite().await.unwrap()).await;
    the_text_of_an_error_is_gone_too(SqlStore::in_memory_sqlite().await.unwrap()).await;
    a_wait_needs_what_it_reads(SqlStore::in_memory_sqlite().await.unwrap()).await;
    no_parent_run_takes_it(SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test]
async fn nobody_takes_a_lost_value_as_data_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let name = format!("taken_{now}");
    let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
    nobody_goes_on(SqlStore::connect(scratch.url()).await.unwrap()).await;
    no_gate_is_passed_by(SqlStore::connect(scratch.url()).await.unwrap()).await;
    a_gate_that_had_ended_stands(SqlStore::connect(scratch.url()).await.unwrap()).await;
    a_loss_is_passed_to_nobody(SqlStore::connect(scratch.url()).await.unwrap()).await;
    says_what_is_not_undone(SqlStore::connect(scratch.url()).await.unwrap()).await;
    the_text_of_an_error_is_gone_too(SqlStore::connect(scratch.url()).await.unwrap()).await;
    a_wait_needs_what_it_reads(SqlStore::connect(scratch.url()).await.unwrap()).await;
    no_parent_run_takes_it(SqlStore::connect(scratch.url()).await.unwrap()).await;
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
    reads_again(SqlStore::connect(scratch.url()).await.unwrap()).await;
}
