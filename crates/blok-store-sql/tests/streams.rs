//! Streams on the host database (CLOUD-8): appends in offset order per partition, an id
//! appended once, retention by time and by size, compaction by key, and `blokctl stream`'s list,
//! tail and reset. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use blok_domain::StreamStart;
use blok_engine::SqlGateway;
use blok_engine::streams::{
    Append, Appended, Holder, Retention, StreamReset, append, append_batch, claim, commit, fetch,
    join_group, list, record_failure, register, reset, sweep, tail,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

async fn add(db: &dyn SqlGateway, stream: &str, id: &str, key: Option<&str>, at: u64) -> Appended {
    let value = json!({ "id": id, "pad": "x".repeat(10) });
    let a = Append {
        stream,
        id,
        key,
        partition: None,
        value: &value,
        now_ms: at,
    };
    append(db, &a).await.unwrap()
}

async fn ids(db: &dyn SqlGateway, stream: &str, part: u32) -> Vec<String> {
    let found = fetch(db, (stream, part), 0, 1_000).await.unwrap();
    found.into_iter().map(|r| r.id).collect()
}

async fn appends_and_partitions(db: &dyn SqlGateway, s: &str) {
    assert_eq!(register(db, s, 4, 0).await.unwrap(), 4);
    assert_eq!(
        register(db, s, 2, 0).await.unwrap(),
        4,
        "a stream never loses partitions"
    );
    let first = add(db, s, "a", Some("cust-1"), 10).await;
    let second = add(db, s, "b", Some("cust-1"), 11).await;
    assert_eq!(first.partition, second.partition, "one key, one partition");
    assert_eq!((first.offset, second.offset), (0, 1));
    let again = add(db, s, "a", Some("cust-1"), 12).await;
    assert_eq!((again.offset, again.appended), (0, false));
    assert_eq!(ids(db, s, first.partition).await, vec!["a", "b"]);
    let total: usize = futures_len(db, s).await;
    assert_eq!(total, 2);
}

async fn futures_len(db: &dyn SqlGateway, s: &str) -> usize {
    let mut n = 0;
    for p in 0..4 {
        n += ids(db, s, p).await.len();
    }
    n
}

/// 16 producers append to one partition at once: every offset 0..N once, no gap.
async fn concurrent_appends_take_every_offset_once(db: Arc<dyn SqlGateway>, s: &str) {
    register(db.as_ref(), s, 1, 0).await.unwrap();
    let tasks: Vec<_> = (0..16)
        .map(|t| {
            let (db, s) = (Arc::clone(&db), s.to_owned());
            tokio::spawn(async move {
                for i in 0..10 {
                    add(db.as_ref(), &s, &format!("{t}-{i}"), None, 1).await;
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    let found = fetch(db.as_ref(), (s, 0), 0, 1_000).await.unwrap();
    let offsets: Vec<u64> = found.iter().map(|r| r.offset).collect();
    assert_eq!(offsets, (0..160).collect::<Vec<u64>>());
}

fn records<'a>(s: &'a str, ids: &'a [String], value: &'a Value) -> Vec<Append<'a>> {
    ids.iter()
        .map(|id| Append {
            stream: s,
            id,
            key: None,
            partition: None,
            value,
            now_ms: 1,
        })
        .collect()
}

/// 8 producers append batches and 8 append single records to one partition at once: every offset
/// once, no gap, and each batch in one run of offsets.
async fn batches_race_single_appends(db: Arc<dyn SqlGateway>, s: &str) {
    register(db.as_ref(), s, 1, 0).await.unwrap();
    let tasks: Vec<_> = (0..16)
        .map(|t| {
            let (db, s) = (Arc::clone(&db), s.to_owned());
            tokio::spawn(async move {
                for i in 0..5 {
                    if t % 2 == 0 {
                        add(db.as_ref(), &s, &format!("one-{t}-{i}"), None, 1).await;
                        continue;
                    }
                    let ids: Vec<String> = (0..20).map(|n| format!("b-{t}-{i}-{n:02}")).collect();
                    let value = json!(1);
                    let batch = records(&s, &ids, &value);
                    let done = append_batch(db.as_ref(), &s, &batch, 1).await.unwrap();
                    assert_eq!(done, 20);
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    let found = fetch(db.as_ref(), (s, 0), 0, 5_000).await.unwrap();
    let offsets: Vec<u64> = found.iter().map(|r| r.offset).collect();
    assert_eq!(offsets, (0..840).collect::<Vec<u64>>());
    for (n, first) in found.iter().enumerate() {
        if first.id.starts_with("b-") && first.id.ends_with("-00") {
            let run = &found[n..n + 20];
            let batch = &first.id[..first.id.len() - 2];
            assert!(run.iter().all(|r| r.id.starts_with(batch)), "{batch}");
            assert!(run.is_sorted_by(|a, b| a.id < b.id), "{batch} in order");
        }
    }
}

/// A batch over several partitions and INSERTs, then the same batch again with new records in it.
async fn a_batch_spans_partitions_and_skips_repeats(db: &dyn SqlGateway, s: &str) {
    register(db, s, 4, 0).await.unwrap();
    let ids: Vec<String> = (0..9_000).map(|n| format!("r{n:05}")).collect();
    let value = json!({ "n": 1 });
    let first = append_batch(db, s, &records(s, &ids[..5_000], &value), 1).await;
    assert_eq!(first.unwrap(), 5_000);
    let again = append_batch(db, s, &records(s, &ids, &value), 1).await;
    assert_eq!(again.unwrap(), 4_000, "only the new ids");
    let mut total = 0;
    for part in 0..4 {
        let found = fetch(db, (s, part), 0, 9_000).await.unwrap();
        total += found.len();
        assert!(found.is_sorted_by(|a, b| a.offset < b.offset));
        assert!(found.is_sorted_by(|a, b| a.id < b.id), "the batch's order");
    }
    assert_eq!(total, 9_000);
}

async fn retention_by_age_and_size(db: &dyn SqlGateway, s: &str) {
    register(db, s, 1, 0).await.unwrap();
    for i in 0..10_u64 {
        add(db, s, &format!("r{i}"), None, 1_000 * i).await;
    }
    let by_age = Retention {
        max_age_ms: Some(5_000),
        ..Retention::default()
    };
    assert_eq!(
        sweep(db, s, &by_age, 9_000).await.unwrap(),
        4,
        "older than 4 s"
    );
    assert_eq!(ids(db, s, 0).await.first().map(String::as_str), Some("r4"));
    let size = fetch(db, (s, 0), 0, 1).await.unwrap()[0]
        .value
        .to_string()
        .len() as u64;
    let by_size = Retention {
        max_bytes: Some(size * 3),
        ..Retention::default()
    };
    assert_eq!(
        sweep(db, s, &by_size, 9_000).await.unwrap(),
        3,
        "6 left, 3 fit"
    );
    assert_eq!(ids(db, s, 0).await, vec!["r7", "r8", "r9"]);
    let tiny = Retention {
        max_bytes: Some(1),
        ..Retention::default()
    };
    sweep(db, s, &tiny, 9_000).await.unwrap();
    assert_eq!(
        ids(db, s, 0).await,
        vec!["r9"],
        "the newest record always stays"
    );
    let next = add(db, s, "r10", None, 9_500).await;
    assert_eq!(next.offset, 10, "offsets go on after a sweep");
}

async fn compaction_keeps_the_newest_of_each_key(db: &dyn SqlGateway, s: &str) {
    register(db, s, 1, 0).await.unwrap();
    for (id, key) in [
        ("1", Some("a")),
        ("2", Some("b")),
        ("3", None),
        ("4", Some("a")),
        ("5", Some("a")),
    ] {
        add(db, s, id, key, 1).await;
    }
    let compact = Retention {
        compact: true,
        ..Retention::default()
    };
    assert_eq!(sweep(db, s, &compact, 2).await.unwrap(), 2);
    assert_eq!(ids(db, s, 0).await, vec!["2", "3", "5"]);
}

async fn list_tail_and_reset(db: &dyn SqlGateway, s: &str) {
    register(db, s, 2, 0).await.unwrap();
    join_group(db, (s, "g"), 2, StreamStart::Earliest, 0)
        .await
        .unwrap();
    join_group(db, (s, "late"), 2, StreamStart::Latest, 0)
        .await
        .unwrap();
    for i in 0..6_u64 {
        let value = json!(i);
        let a = Append {
            stream: s,
            id: &format!("t{i}"),
            key: None,
            partition: Some(0),
            value: &value,
            now_ms: 100 * i,
        };
        append(db, &a).await.unwrap();
    }
    let streams = list(db).await.unwrap();
    let mine = streams.iter().find(|x| x.name == s).unwrap();
    assert_eq!(
        (mine.partitions, mine.records, mine.groups.len()),
        (2, 6, 4)
    );
    let g0 = mine
        .groups
        .iter()
        .find(|g| g.group == "g" && g.partition == 0)
        .unwrap();
    assert_eq!((g0.next_offset, g0.head, g0.lag), (0, 6, 6));
    let tailed: Vec<Value> = tail(db, s, Some(0), 2)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.value)
        .collect();
    assert_eq!(tailed, vec![json!(4), json!(5)]);
    resets(db, s).await;
}

/// Where `group` of `s` is in partition 0.
async fn at(db: &dyn SqlGateway, s: &str, group: &str) -> u64 {
    let streams = list(db).await.unwrap();
    let mine = streams.into_iter().find(|x| x.name == s).unwrap();
    let g = mine
        .groups
        .into_iter()
        .find(|g| g.group == group && g.partition == 0);
    g.unwrap().next_offset
}

async fn resets(db: &dyn SqlGateway, s: &str) {
    let all = reset(db, (s, "g"), StreamReset::Latest, None, 1).await;
    assert_eq!(all.unwrap(), 2);
    assert_eq!(at(db, s, "g").await, 6);
    reset(db, (s, "g"), StreamReset::Offset(2), Some(0), 1)
        .await
        .unwrap();
    assert_eq!(at(db, s, "g").await, 2);
    reset(db, (s, "g"), StreamReset::Time(250), Some(0), 1)
        .await
        .unwrap();
    assert_eq!(
        at(db, s, "g").await,
        3,
        "the first record at or after the time"
    );
    reset(db, (s, "late"), StreamReset::Earliest, None, 1)
        .await
        .unwrap();
    assert_eq!(at(db, s, "late").await, 0);
    a_move_wins_over_the_record_in_flight(db, s).await;
    let nobody = reset(db, (s, "nobody"), StreamReset::Earliest, None, 1).await;
    assert_eq!(nobody.unwrap(), 0);
}

/// A worker still busy with record 3 when its group goes back renews its hold, but neither its
/// success nor its failure moves the group.
async fn a_move_wins_over_the_record_in_flight(db: &dyn SqlGateway, s: &str) {
    let mut h = Holder {
        stream: s,
        group: "g",
        partition: 0,
        owner: "busy",
        replays: 0,
    };
    let held = claim(db, &h, 1_000, 1).await.unwrap().unwrap();
    assert_eq!(held.next_offset, 3);
    h.replays = held.replays;
    reset(db, (s, "g"), StreamReset::Earliest, Some(0), 2)
        .await
        .unwrap();
    let renewed = claim(db, &h, 1_000, 3).await.unwrap().unwrap();
    assert_eq!(renewed.replays, held.replays + 1);
    assert!(!commit(db, &h, 3, 4).await.unwrap());
    assert!(!record_failure(db, &h, 1, &json!({}), 4).await.unwrap());
    assert_eq!(at(db, s, "g").await, 0);
    h.replays = renewed.replays;
    assert!(commit(db, &h, 0, 5).await.unwrap());
}

async fn scenario(store: Arc<SqlStore>, tag: &str) {
    let db = Arc::clone(&store) as Arc<dyn SqlGateway>;
    appends_and_partitions(db.as_ref(), &format!("parts-{tag}")).await;
    concurrent_appends_take_every_offset_once(Arc::clone(&db), &format!("race-{tag}")).await;
    batches_race_single_appends(Arc::clone(&db), &format!("batches-{tag}")).await;
    a_batch_spans_partitions_and_skips_repeats(db.as_ref(), &format!("bulk-{tag}")).await;
    retention_by_age_and_size(db.as_ref(), &format!("ret-{tag}")).await;
    compaction_keeps_the_newest_of_each_key(db.as_ref(), &format!("compact-{tag}")).await;
    list_tail_and_reset(db.as_ref(), &format!("admin-{tag}")).await;
}

fn tag(db: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{db}{}", nanos.as_nanos() % 1_000_000_000)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_on_sqlite() {
    let dir = std::env::temp_dir().join(format!("blok-streams-{}.sqlite", tag("f")));
    let url = format!("sqlite://{}?mode=rwc", dir.display());
    let store = SqlStore::connect(&url).await.unwrap();
    scenario(Arc::new(store), &tag("sq")).await;
    let _ = std::fs::remove_file(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    scenario(Arc::new(SqlStore::connect(&dsn).await.unwrap()), &tag("pg")).await;
}
