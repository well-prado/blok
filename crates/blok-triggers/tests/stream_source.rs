//! A stream fed by a node that listens to a broker (`trigger.stream.source`, ADR 0061): what it
//! delivers is stored once with its cursor, only for the replica that holds the source, and it
//! waits while the consumers are far behind. On `SQLite`, and on Postgres when
//! `BLOK_TEST_POSTGRES_URL` names a server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, StreamSource, StreamStart};
use blok_engine::streams::{fetch, join_group, list};
use blok_engine::streams_source::{
    SourceMessage, claim_source, deliver, forget_other_calls, sweep_read,
};
use blok_engine::{Engine, EngineBuilder, NodeContext, NodeHandler, SqlGateway};
use blok_store_sql::SqlStore;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, SourcePoll, SourceWorker,
};
use serde_json::{Value, json};

fn contract() -> NodeContract {
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut c = NodeContract::new("t/listen@1", open(), open());
    c.effects = vec![blok_domain::STREAM_SOURCE.to_owned()];
    c.errors = vec!["upstream_unavailable".to_owned()];
    c
}

fn message(n: u64) -> SourceMessage {
    serde_json::from_value(json!({ "id": format!("m{n}"), "value": { "n": n } })).unwrap()
}

/// Delivers the batches it is given, one per call, and notes the cursor each call starts from.
struct Broker {
    contract: NodeContract,
    batches: Mutex<Vec<Vec<SourceMessage>>>,
    cursors: Mutex<Vec<Value>>,
    down: Mutex<bool>,
}

#[async_trait]
impl NodeHandler for Broker {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let feed = ctx.source.as_ref().unwrap();
        self.cursors.lock().unwrap().push(feed.cursor.clone());
        if *self.down.lock().unwrap() {
            let why = "no answer";
            let err = BlokError::new(
                "upstream_unavailable",
                why,
                "t/listen@1",
                ErrorCategory::Dependency,
            );
            return Err(err);
        }
        let next = {
            let mut batches = self.batches.lock().unwrap();
            (!batches.is_empty()).then(|| batches.remove(0))
        };
        if let Some(batch) = next {
            let last = json!({ "after": batch.last().map(|m| m.id.clone()) });
            feed.sink.deliver(&batch, Some(&last)).await?;
        }
        Ok(json!({}))
    }
}

fn broker(batches: Vec<Vec<SourceMessage>>) -> Arc<Broker> {
    Arc::new(Broker {
        contract: contract(),
        batches: Mutex::new(batches),
        cursors: Mutex::default(),
        down: Mutex::new(false),
    })
}

fn source() -> StreamSource {
    serde_json::from_value(json!({ "node": "t/listen@1" })).unwrap()
}

fn engine(node: Arc<dyn NodeHandler>) -> Arc<Engine> {
    Arc::new(EngineBuilder::new().node(node).build().unwrap().0)
}

fn worker(node: Arc<dyn NodeHandler>, db: &Arc<SqlStore>, id: &str) -> SourceWorker {
    let db = Arc::clone(db) as Arc<dyn SqlGateway>;
    let groups = vec!["g".to_owned()];
    SourceWorker::new(engine(node), db, ("inbox".into(), 1, source()), groups, id)
}

async fn values(db: &SqlStore) -> Vec<Value> {
    let found = fetch(db, ("inbox", 0), 0, 100).await.unwrap();
    found.into_iter().map(|r| r.value["n"].clone()).collect()
}

async fn delivers_once_and_resumes(db: Arc<SqlStore>) {
    // The broker sends m2 again, as after a crash between the store and the acknowledgement.
    let node = broker(vec![
        vec![message(1), message(2)],
        vec![message(2), message(3)],
    ]);
    let one = worker(Arc::clone(&node) as Arc<dyn NodeHandler>, &db, "one");
    one.start().await.unwrap();
    for _ in 0..2 {
        let polled = one.poll().await.unwrap();
        assert!(matches!(polled, SourcePoll::Ended { delivered: 2, .. }));
    }
    assert_eq!(values(&db).await, [json!(1), json!(2), json!(3)]);

    // Another replica waits while the first holds the source, then goes on from its cursor.
    let two = worker(Arc::clone(&node) as Arc<dyn NodeHandler>, &db, "two");
    two.start().await.unwrap();
    assert!(matches!(two.poll().await.unwrap(), SourcePoll::NotHeld));
    one.release().await.unwrap();
    two.poll().await.unwrap();
    assert_eq!(
        *node.cursors.lock().unwrap(),
        [
            Value::Null,
            json!({ "after": "m2" }),
            json!({ "after": "m3" })
        ]
    );

    // A delivery by the replica that lost the source stores nothing and moves no cursor.
    let late = [message(9)];
    let lost = deliver(db.as_ref(), ("inbox", "one"), (&late, None), 1).await;
    assert_eq!(lost.unwrap_err().code, "source_lost");
    assert_eq!(values(&db).await.len(), 3);

    counts_failures(&db, &node, &two).await;
}

/// Says when to be called again, or fails.
struct Feed {
    contract: NodeContract,
    calls: std::sync::atomic::AtomicU32,
    next: Result<u64, u64>,
}

#[async_trait]
impl NodeHandler for Feed {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.next {
            Ok(at) => Ok(json!({ "nextAt": at })),
            Err(asked) => {
                let down = ErrorCategory::Dependency;
                let err = BlokError::new("upstream_unavailable", "later", "t/listen@1", down);
                Err(err.with_retry_after_ms(asked))
            }
        }
    }
}

fn feed(next: Result<u64, u64>) -> Arc<Feed> {
    let mut contract = contract();
    let output = json!({ "type": "object", "properties": { "nextAt": { "type": "integer" } } });
    contract.output = serde_json::from_value(output).unwrap();
    assert!(contract.is_polled_source());
    Arc::new(Feed {
        contract,
        calls: std::sync::atomic::AtomicU32::new(0),
        next,
    })
}

fn calls(node: &Feed) -> u32 {
    node.calls.load(std::sync::atomic::Ordering::SeqCst)
}

/// BLOK-472: nobody calls a source that polls before the time it named, not even another process,
/// and the app's next wake is that time.
async fn is_called_when_it_said(db: Arc<SqlStore>) {
    let far = 4_000_000_000_000;
    let node = feed(Ok(far));
    let handler = || Arc::clone(&node) as Arc<dyn NodeHandler>;
    let one = worker(handler(), &db, "one");
    one.start().await.unwrap();
    is_due_before(&db, far).await;
    for _ in 0..2 {
        let polled = one.poll().await.unwrap();
        assert!(
            matches!(polled, SourcePoll::Ended { delivered: 0, next_at_ms: Some(at) } if at == far)
        );
    }
    assert_eq!(calls(&node), 1);
    assert_eq!(db.next_wake_ms().await.unwrap(), Some(far));
    one.release().await.unwrap();
    assert_eq!(
        db.next_wake_ms().await.unwrap(),
        Some(far),
        "a stop keeps it"
    );
    let two = worker(handler(), &db, "two");
    two.start().await.unwrap();
    two.poll().await.unwrap();
    assert_eq!(calls(&node), 1, "a new process called it early");
    two.release().await.unwrap();

    another_feed_is_looked_at_at_once(&db, &node).await;
    a_failure_waits_as_asked(&db, far).await;
}

/// Stopped before its first call, the app is woken for it.
async fn is_due_before(db: &Arc<SqlStore>, far: u64) {
    let due = db.next_wake_ms().await.unwrap();
    assert!(due.is_some_and(|at| at < far), "{due:?}");
}

async fn another_feed_is_looked_at_at_once(db: &Arc<SqlStore>, node: &Arc<Feed>) {
    let mut other = source();
    other.inputs = json!({ "url": "https://example.com/feed" });
    let gateway = Arc::clone(db) as Arc<dyn SqlGateway>;
    let stream = ("inbox".into(), 1, other);
    let three = SourceWorker::new(
        engine(Arc::clone(node) as Arc<dyn NodeHandler>),
        gateway,
        stream,
        vec![],
        "three",
    );
    three.poll().await.unwrap();
    assert_eq!(calls(node), 2);
    three.release().await.unwrap();
}

/// BLOK-472: one that fails is tried again after what the service asked, and the app may sleep until
/// then.
async fn a_failure_waits_as_asked(db: &Arc<SqlStore>, far: u64) {
    let down = feed(Err(7_200_000));
    let four = worker(Arc::clone(&down) as Arc<dyn NodeHandler>, db, "four");
    let polled = four.poll().await.unwrap();
    assert!(matches!(
        polled,
        SourcePoll::Failed {
            attempts: 1,
            retry_ms: 7_200_000,
            ..
        }
    ));
    let next = db.next_wake_ms().await.unwrap().unwrap();
    assert!(next < far && next > 1_700_000_000_000, "{next}");

    // A source nobody calls any more wakes nobody.
    forget_other_calls(db.as_ref(), &["inbox"]).await.unwrap();
    assert_eq!(db.next_wake_ms().await.unwrap(), Some(next));
    forget_other_calls(db.as_ref(), &["elsewhere"])
        .await
        .unwrap();
    assert_eq!(db.next_wake_ms().await.unwrap(), None);
}

/// Failures are counted and shown, and a call that ends well clears them.
async fn counts_failures(db: &Arc<SqlStore>, node: &Broker, two: &SourceWorker) {
    *node.down.lock().unwrap() = true;
    for n in 1..=2 {
        let polled = two.poll().await.unwrap();
        assert!(matches!(polled, SourcePoll::Failed { attempts, .. } if attempts == n));
    }
    let shown = list(db.as_ref()).await.unwrap().remove(0).source.unwrap();
    assert_eq!((shown.attempts, shown.delivered), (2, 4));
    assert_eq!(shown.last_error.unwrap()["code"], "upstream_unavailable");
    *node.down.lock().unwrap() = false;
    two.poll().await.unwrap();
    let shown = list(db.as_ref()).await.unwrap().remove(0).source.unwrap();
    assert_eq!((shown.attempts, shown.last_error), (0, None));
    two.release().await.unwrap();
}

#[tokio::test]
async fn what_a_source_delivers_is_stored_once_with_its_cursor() {
    delivers_once_and_resumes(Arc::new(SqlStore::in_memory_sqlite().await.unwrap())).await;
}

#[tokio::test]
async fn what_a_source_delivers_is_stored_once_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("stream_source_{}", std::process::id());
    let scratch = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let db = Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    delivers_once_and_resumes(Arc::clone(&db)).await;
    is_called_when_it_said(db).await;
    scratch.drop_database().await.unwrap();
}

#[tokio::test]
async fn a_source_that_polls_is_called_when_it_said() {
    is_called_when_it_said(Arc::new(SqlStore::in_memory_sqlite().await.unwrap())).await;
}

#[tokio::test]
async fn a_source_waits_while_its_consumers_are_far_behind() {
    let db = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let node = broker(vec![vec![message(1), message(2)], vec![message(3)]]);
    let one = worker(node, &db, "one").with_limits(20_000, 2);
    one.start().await.unwrap();
    join_group(db.as_ref(), ("inbox", "g"), 1, StreamStart::Earliest, 1)
        .await
        .unwrap();
    one.poll().await.unwrap();
    let held = tokio::time::timeout(Duration::from_millis(700), one.poll()).await;
    assert!(held.is_err(), "two records are unread and two is the limit");
    assert_eq!(values(&db).await.len(), 2);
}

#[tokio::test]
async fn only_what_every_group_ran_is_swept() {
    let db = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let node = broker(vec![vec![message(1), message(2), message(3)]]);
    let one = worker(node, &db, "one");
    one.start().await.unwrap();
    join_group(db.as_ref(), ("inbox", "g"), 1, StreamStart::Earliest, 1)
        .await
        .unwrap();
    one.poll().await.unwrap();
    let groups = ["g".to_owned()];
    let all = u64::MAX / 4;
    let swept = sweep_read(db.as_ref(), "inbox", &groups, all).await;
    assert_eq!(swept.unwrap(), 0, "nothing has run yet");
    let moved = "UPDATE blok_stream_offsets SET next_offset = 2";
    let statement = serde_json::from_value(json!({ "sql": moved })).unwrap();
    db.run(&[statement]).await.unwrap();
    let swept = sweep_read(db.as_ref(), "inbox", &groups, all).await;
    assert_eq!(swept.unwrap(), 2);
    assert_eq!(values(&db).await, [json!(3)]);
}

/// JavaScript and Python handlers get `ctx.deliver` and `ctx.cursor`; a call that is not a
/// source's is refused.
#[tokio::test]
async fn handlers_deliver_through_ctx() {
    const JS: &str = r#"export default async (input, ctx) => ({ stored:
        await ctx.deliver([{ id: "a", key: "k\u0000", value: { n: 1 } }, { id: "b", orderBy: "p0", value: { n: 2 } }], { at: (ctx.cursor?.at ?? 0) + 1 }) });"#;
    const PY: &str = r#"
def execute(input, ctx):
    at = (ctx.get("cursor") or {}).get("at", 0)
    return {"stored": ctx["deliver"]([{"id": "c", "value": {"n": 3}}], {"at": at + 1})}
"#;
    let dir = std::env::temp_dir().join(format!("blok-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let pool = Arc::new(LocalWorkerPool::new());
    for (kind, file, body) in [
        (LocalWorkerKind::NodeJs, "a.mjs", JS),
        (LocalWorkerKind::Bun, "b.mjs", JS),
        (LocalWorkerKind::Python3, "c.py", PY),
    ] {
        let path = dir.join(file);
        std::fs::write(&path, body).unwrap();
        let launch = Arc::new(kind.launch());
        let handler = LocalScriptNodeHandler::new(contract(), launch, path, Arc::clone(&pool));
        let node = Arc::new(handler) as Arc<dyn NodeHandler>;
        let refused = engine(Arc::clone(&node))
            .call("t/listen@1", json!({}))
            .await;
        assert!(refused.unwrap_err().message.contains("source"));
        let one = worker(node, &db, "one");
        one.start().await.unwrap();
        let polled = one.poll().await.unwrap();
        assert!(matches!(polled, SourcePoll::Ended { .. }), "{polled:?}");
    }
    assert_eq!(values(&db).await, [json!(1), json!(2), json!(3)]);
    let held = claim_source(db.as_ref(), ("inbox", "one"), 1, 1).await;
    assert_eq!(held.unwrap().unwrap().cursor, json!({ "at": 3 }));
    std::fs::remove_dir_all(&dir).unwrap();
}
