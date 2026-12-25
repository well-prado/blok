//! `ctx.kv` on the project database (ADR 0050): values with TTL, exact counters, publish, and a
//! cache that never serves a value another write replaced. On SQLite, and on Postgres (two
//! stores on one database, as two replicas) when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use blok_engine::{KvDeliver, KvOp, KvStore, SqlGateway, SqlStatement};
use blok_store_sql::{SqlKv, SqlStore};
use serde_json::{Value, json};

#[derive(Default)]
struct Hub(Mutex<Vec<(String, Value)>>);

impl KvDeliver for Hub {
    fn deliver(&self, channel: &str, payload: Value) -> usize {
        self.0.lock().unwrap().push((channel.to_owned(), payload));
        1
    }
}

fn get(key: &str) -> KvOp {
    KvOp::Get {
        key: key.into(),
        fresh: false,
    }
}

fn set(key: &str, value: Value, ttl_ms: Option<u64>) -> KvOp {
    KvOp::Set {
        key: key.into(),
        value,
        ttl_ms,
    }
}

fn incr(key: &str, by: i64, ttl_ms: Option<u64>) -> KvOp {
    KvOp::Incr {
        key: key.into(),
        by,
        ttl_ms,
    }
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// What every store must do, whatever the database.
async fn behaves(kv: &SqlKv, p: &str) {
    values(kv, p).await;
    ttls(kv, p).await;
    counters(kv, p).await;
    not_numbers(kv, p).await;
}

async fn values(kv: &SqlKv, p: &str) {
    let k = |name: &str| format!("{p}:{name}");
    assert_eq!(kv.call(get(&k("none"))).await.unwrap(), Value::Null);
    kv.call(set(&k("a"), json!({"n": 1}), None)).await.unwrap();
    assert_eq!(kv.call(get(&k("a"))).await.unwrap(), json!({"n": 1}));
    // A cached value is replaced by the next write.
    kv.call(set(&k("a"), json!([2]), None)).await.unwrap();
    assert_eq!(kv.call(get(&k("a"))).await.unwrap(), json!([2]));
    kv.call(KvOp::Del { key: k("a") }).await.unwrap();
    assert_eq!(kv.call(get(&k("a"))).await.unwrap(), Value::Null);
}

async fn ttls(kv: &SqlKv, p: &str) {
    let k = |name: &str| format!("{p}:{name}");
    // Long enough that a busy CI machine reads the value before it expires.
    kv.call(set(&k("short"), json!("x"), Some(1_000)))
        .await
        .unwrap();
    assert_eq!(kv.call(get(&k("short"))).await.unwrap(), json!("x"));
    tokio::time::sleep(Duration::from_millis(1_050)).await;
    assert_eq!(kv.call(get(&k("short"))).await.unwrap(), Value::Null);
    let fresh = KvOp::Get {
        key: k("short"),
        fresh: true,
    };
    assert_eq!(kv.call(fresh).await.unwrap(), Value::Null);
    let err = kv.call(get("")).await.unwrap_err();
    assert_eq!(err.code, "kv_invalid");
}

async fn counters(kv: &SqlKv, p: &str) {
    let k = |name: &str| format!("{p}:{name}");
    assert_eq!(kv.call(incr(&k("c"), 1, None)).await.unwrap(), json!(1));
    assert_eq!(kv.call(incr(&k("c"), 5, None)).await.unwrap(), json!(6));
    assert_eq!(kv.call(incr(&k("c"), -10, None)).await.unwrap(), json!(-4));
    assert_eq!(kv.call(get(&k("c"))).await.unwrap(), json!(-4));
    // A window: the TTL is set when the counter starts and kept by later increments.
    assert_eq!(
        kv.call(incr(&k("w"), 1, Some(1_000))).await.unwrap(),
        json!(1)
    );
    assert_eq!(
        kv.call(incr(&k("w"), 1, Some(1_000))).await.unwrap(),
        json!(2)
    );
    tokio::time::sleep(Duration::from_millis(1_050)).await;
    assert_eq!(
        kv.call(incr(&k("w"), 1, Some(1_000))).await.unwrap(),
        json!(1)
    );
}

async fn not_numbers(kv: &SqlKv, p: &str) {
    let k = |name: &str| format!("{p}:{name}");
    kv.call(set(&k("s"), json!("text"), None)).await.unwrap();
    let err = kv.call(incr(&k("s"), 1, None)).await.unwrap_err();
    assert_eq!(err.code, "kv_not_a_number");
    kv.call(set(&k("f"), json!(2.5), None)).await.unwrap();
    let err = kv.call(incr(&k("f"), 1, None)).await.unwrap_err();
    assert_eq!(err.code, "kv_not_a_number");
    assert_eq!(kv.call(get(&k("f"))).await.unwrap(), json!(2.5));
}

#[tokio::test]
async fn sqlite_store_keeps_values_counters_and_ttls() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let hub = Arc::new(Hub::default());
    let kv = SqlKv::new(store, Some(hub.clone()), 100);
    behaves(&kv, "sqlite").await;
    let sent = KvOp::Publish {
        channel: "room".into(),
        payload: json!({"hi": 1}),
    };
    assert_eq!(kv.call(sent).await.unwrap(), json!(1));
    assert_eq!(
        hub.0.lock().unwrap().as_slice(),
        &[("room".to_owned(), json!({"hi": 1}))]
    );
}

#[tokio::test]
async fn sweep_deletes_expired_rows_only() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let kv = SqlKv::new(Arc::clone(&store), None, 100);
    kv.call(set("gone", json!(1), Some(1))).await.unwrap();
    kv.call(set("kept", json!(1), Some(60_000))).await.unwrap();
    kv.call(set("forever", json!(1), None)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(kv.sweep_expired().await.unwrap(), 1);
    assert_eq!(kv.call(get("kept")).await.unwrap(), json!(1));
    assert_eq!(kv.call(get("forever")).await.unwrap(), json!(1));
}

#[tokio::test]
async fn a_full_cache_evicts_and_still_answers() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let kv = SqlKv::new(store, None, 4);
    for i in 0..20 {
        kv.call(set(&format!("k{i}"), json!(i), None))
            .await
            .unwrap();
        assert_eq!(kv.call(get(&format!("k{i}"))).await.unwrap(), json!(i));
    }
    for i in 0..20 {
        assert_eq!(kv.call(get(&format!("k{i}"))).await.unwrap(), json!(i));
    }
}

/// Polls `kv` until `key` reads `want` (a `NOTIFY` takes a moment to arrive).
async fn eventually(kv: &SqlKv, key: &str, want: Value) {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = kv.call(get(key)).await.unwrap();
        if last == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(last, want, "{key} never read {want}");
}

#[tokio::test]
async fn postgres_replicas_share_values_counters_and_publishes_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store_a = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let store_b = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let hub_b = Arc::new(Hub::default());
    let a = Arc::new(SqlKv::new(store_a, None, 100));
    let b = Arc::new(SqlKv::new(store_b, Some(hub_b.clone()), 100));
    a.start(Some(&dsn));
    b.start(Some(&dsn));
    let p = unique("pg");
    behaves(&a, &p).await;

    // B caches a value; A replaces it; B's cache drops it on A's NOTIFY.
    let key = format!("{p}:shared");
    a.call(set(&key, json!(1), None)).await.unwrap();
    eventually(&b, &key, json!(1)).await;
    a.call(set(&key, json!(2), None)).await.unwrap();
    eventually(&b, &key, json!(2)).await;
    a.call(KvOp::Del { key: key.clone() }).await.unwrap();
    eventually(&b, &key, Value::Null).await;

    // Counters are exact under concurrent increments from both replicas.
    let counter = format!("{p}:hits");
    let mut tasks = Vec::new();
    for i in 0..200 {
        let kv = if i % 2 == 0 {
            Arc::clone(&a)
        } else {
            Arc::clone(&b)
        };
        let counter = counter.clone();
        tasks.push(tokio::spawn(async move {
            kv.call(incr(&counter, 1, None)).await.unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let fresh = KvOp::Get {
        key: counter,
        fresh: true,
    };
    assert_eq!(a.call(fresh).await.unwrap(), json!(200));

    // A publish on A reaches B's subscribers, one too big for a `NOTIFY` too.
    let channel = format!("{p}:room");
    let long = KvOp::Publish {
        channel: channel.clone(),
        payload: json!("x".repeat(50_000)),
    };
    a.call(long).await.unwrap();
    let sent = KvOp::Publish {
        channel: channel.clone(),
        payload: json!({"n": 7}),
    };
    assert_eq!(a.call(sent).await.unwrap(), json!(0));
    let mut heard = false;
    for _ in 0..200 {
        heard = {
            let all = hub_b.0.lock().unwrap();
            all.iter().filter(|(c, _)| *c == channel).count() == 2
        };
        if heard {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(heard, "B never heard both publishes");
}

/// BLOK-302: a replica that dies after a commit, before its note, leaves the others the value they
/// have in their caches; they ask the table again within seconds.
#[tokio::test]
async fn a_write_nobody_told_of_is_read_within_seconds_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let kv = Arc::new(SqlKv::new(Arc::clone(&store), None, 100));
    kv.start(Some(&dsn));
    let key = format!("{}:untold", unique("pg"));
    kv.call(set(&key, json!("old"), None)).await.unwrap();
    let write = |value: &str| SqlStatement {
        sql: "UPDATE blok_kv SET value_json = $1 WHERE kv_key = $2".to_owned(),
        params: vec![json!(value), json!(key)],
        expect: None,
    };
    // The cache serves once its `LISTEN` holds: a value written behind it is not seen at once.
    let mut turn = 0;
    loop {
        let before = kv.call(get(&key)).await.unwrap();
        turn += 1;
        let next = format!("\"v{turn}\"");
        store.run(&[write(&next)]).await.unwrap();
        if kv.call(get(&key)).await.unwrap() == before {
            break;
        }
        assert!(turn < 200, "the cache never served");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let started = std::time::Instant::now();
    while kv.call(get(&key)).await.unwrap() != json!(format!("v{turn}")) {
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "still the old value"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// BLOK-302: writes made at once share the wait for the disk. Every commit here waits 100 ms before
/// its flush, so 30 writes that go one at a time take 3 s, and longer where the disk is slow: the
/// limit is half of what this machine takes for one, 30 times.
#[tokio::test]
async fn writes_at_once_do_not_wait_for_each_other_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let slow = format!("{dsn}{sep}options=-c%20commit_delay%3D100000%20-c%20commit_siblings%3D0");
    let kv = Arc::new(SqlKv::new(
        Arc::new(SqlStore::connect(&slow).await.unwrap()),
        None,
        100,
    ));
    let p = unique("pg");
    let started = std::time::Instant::now();
    for i in 0..5 {
        let key = format!("{p}:alone:{i}");
        kv.call(set(&key, json!(i), None)).await.unwrap();
    }
    let one = started.elapsed() / 5;
    let started = std::time::Instant::now();
    let writes = (0..30).map(|i| {
        let (kv, key) = (Arc::clone(&kv), format!("{p}:{i}"));
        tokio::spawn(async move { kv.call(set(&key, json!(i), None)).await.unwrap() })
    });
    for write in writes.collect::<Vec<_>>() {
        write.await.unwrap();
    }
    let took = started.elapsed();
    assert!(
        took < one * 15,
        "30 writes took {took:?}, and one takes {one:?}"
    );
}

/// ADR 0064: what `realtime/publish@1` sends goes out with its transaction, and only then.
async fn publishes_at_commit(store: &SqlStore, hub: &Hub, channel: &str) {
    let write = SqlStatement {
        sql: "SELECT 1".to_owned(),
        params: vec![],
        expect: None,
    };
    let heard = || {
        let heard = hub.0.lock().unwrap();
        let mine = heard.iter().filter(|(c, _)| c == channel);
        mine.map(|(_, m)| m.clone()).collect::<Vec<_>>()
    };
    // Too big for a `NOTIFY` (BLOK-374): it keeps its place among the others.
    let long = |c: &str| json!(c.repeat(100_000));
    let undone = store.begin().await.unwrap();
    undone
        .run(std::slice::from_ref(&write), false)
        .await
        .unwrap();
    undone.publish(channel, &long("u")).await.unwrap();
    undone.rollback().await.unwrap();
    let done = store.begin().await.unwrap();
    done.run(&[write], false).await.unwrap();
    done.publish(channel, &long("k")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(heard().is_empty(), "sent before the commit");
    done.commit(None).await.unwrap();
    // One that wrote nothing still tells.
    let alone = store.begin().await.unwrap();
    alone.publish(channel, &json!("alone")).await.unwrap();
    alone.commit(None).await.unwrap();
    store.publish(channel, &long("o")).await.unwrap();
    store.publish(channel, &json!("last")).await.unwrap();
    for _ in 0..100 {
        if heard().len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let sent = [long("k"), json!("alone"), long("o"), json!("last")];
    assert!(heard() == sent, "{} heard", heard().len());
}

#[tokio::test]
async fn a_message_leaves_with_its_transaction() {
    let hub = Arc::new(Hub::default());
    let sqlite = Arc::new(SqlStore::connect("sqlite::memory:").await.unwrap());
    let _kv = SqlKv::new(Arc::clone(&sqlite), Some(Arc::clone(&hub) as _), 0);
    publishes_at_commit(&sqlite, &hub, "run:1").await;
}

#[tokio::test]
async fn a_message_leaves_with_its_transaction_on_postgres_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let hub = Arc::new(Hub::default());
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let kv = Arc::new(SqlKv::new(
        Arc::clone(&store),
        Some(Arc::clone(&hub) as _),
        0,
    ));
    kv.start(Some(&dsn));
    tokio::time::sleep(Duration::from_secs(1)).await;
    publishes_at_commit(&store, &hub, &unique("run")).await;
}
