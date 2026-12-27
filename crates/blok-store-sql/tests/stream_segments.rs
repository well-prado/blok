//! The file-segment tier of streams (CLOUD-9) over the host database: records move from the
//! database into segments, reads by offset span both, a crash between the append and the
//! delete leaves no duplicate, and retention deletes whole segments. On SQLite, and on Postgres
//! when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use blok_domain::StreamStart;
use blok_engine::SqlGateway;
use blok_engine::streams::{Append, Retention, StreamReset, append, fetch, join_group, register};
use blok_engine::streams_move::{apply_move, list_spanning, plan_move};
use blok_engine::streams_tier::{
    SegmentTier, TierPolicy, fetch_spanning, sweep_spanning, tier_out,
};
use blok_store_sql::{FsyncPolicy, SegmentConfig, SegmentStore, SqlStore};
use serde_json::json;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn segments(name: &str) -> (Dir, SegmentStore) {
    let dir = Dir(std::env::temp_dir().join(format!("blok-tier-{name}-{}", nanos())));
    let config = SegmentConfig {
        max_segment_bytes: 2_048,
        fsync: FsyncPolicy::Always,
        index_every: 256,
    };
    let store = SegmentStore::open(&dir.0, config).unwrap();
    (dir, store)
}

async fn fill(db: &dyn SqlGateway, s: &str, n: u64, at: u64) {
    register(db, s, 1, 0).await.unwrap();
    for i in 0..n {
        let value = json!({ "i": i, "pad": "y".repeat(40) });
        let a = Append {
            stream: s,
            id: &format!("r{i}"),
            key: None,
            partition: Some(0),
            value: &value,
            now_ms: at + i,
        };
        append(db, &a).await.unwrap();
    }
}

async fn offsets(
    db: &dyn SqlGateway,
    tier: &dyn SegmentTier,
    s: &str,
    from: u64,
    n: u32,
) -> Vec<u64> {
    let found = fetch_spanning(db, Some(tier), (s, 0), from, n)
        .await
        .unwrap();
    found.into_iter().map(|r| r.offset).collect()
}

async fn in_db(db: &dyn SqlGateway, s: &str) -> Vec<u64> {
    let found = fetch(db, (s, 0), 0, 10_000).await.unwrap();
    found.into_iter().map(|r| r.offset).collect()
}

async fn moves_by_count_and_reads_span(db: &dyn SqlGateway, s: &str) {
    let (_dir, tier) = segments("count");
    fill(db, s, 50, 1_000).await;
    let policy = TierPolicy {
        keep_records: 10,
        keep_age_ms: None,
        batch: 7,
    };
    assert_eq!(
        tier_out(db, &tier, (s, 0), &policy, 5_000).await.unwrap(),
        40
    );
    assert_eq!(
        in_db(db, s).await,
        (40..50).collect::<Vec<_>>(),
        "the newest 10 stay"
    );
    assert!(tier.stats(s, 0).unwrap().segments > 1);
    assert_eq!(
        offsets(db, &tier, s, 0, 1_000).await,
        (0..50).collect::<Vec<_>>()
    );
    assert_eq!(
        offsets(db, &tier, s, 35, 10).await,
        (35..45).collect::<Vec<_>>(),
        "spans both"
    );
    assert_eq!(
        offsets(db, &tier, s, 45, 10).await,
        (45..50).collect::<Vec<_>>()
    );
    let one = fetch_spanning(db, Some(&tier), (s, 0), 12, 1)
        .await
        .unwrap();
    assert_eq!(one[0].value["i"], 12);
    assert_eq!(one[0].id, "r12");
    assert_eq!(
        tier_out(db, &tier, (s, 0), &policy, 5_000).await.unwrap(),
        0,
        "nothing more"
    );
}

/// Moving a group back into the segments counts what is there, once.
async fn a_group_moves_over_both(db: &dyn SqlGateway, s: &str) {
    let (_dir, tier) = segments("move");
    fill(db, s, 50, 1_000).await;
    join_group(db, (s, "g"), 1, StreamStart::Latest, 1)
        .await
        .unwrap();
    let policy = TierPolicy {
        keep_records: 10,
        keep_age_ms: None,
        batch: 7,
    };
    tier_out(db, &tier, (s, 0), &policy, 5_000).await.unwrap();
    let plan = async |to| {
        plan_move(db, Some(&tier), (s, "g"), to, None)
            .await
            .unwrap()[0]
    };
    let whole = plan(StreamReset::Earliest).await;
    assert_eq!((whole.to, whole.again, whole.skips), (0, 50, 0));
    let in_segments = plan(StreamReset::Time(1_030)).await;
    assert_eq!((in_segments.to, in_segments.again), (30, 20));
    let in_database = plan(StreamReset::Time(1_045)).await;
    assert_eq!((in_database.to, in_database.again), (45, 5));

    apply_move(db, (s, "g"), &[in_segments], 2).await.unwrap();
    let lag = async |tier| {
        let streams = list_spanning(db, tier).await.unwrap();
        let mine = streams.iter().find(|x| x.name == s).unwrap();
        (mine.groups[0].next_offset, mine.groups[0].lag)
    };
    assert_eq!(lag(Some(&tier as &dyn SegmentTier)).await, (30, 20));
    let ahead = plan(StreamReset::Offset(42)).await;
    assert_eq!((ahead.again, ahead.skips), (0, 12));
    let past = plan_move(db, Some(&tier), (s, "g"), StreamReset::Offset(51), None).await;
    assert_eq!(past.unwrap_err().code, "offset_past_the_end");
}

async fn moves_by_age(db: &dyn SqlGateway, s: &str) {
    let (_dir, tier) = segments("age");
    fill(db, s, 20, 1_000).await;
    let policy = TierPolicy {
        keep_records: 1_000,
        keep_age_ms: Some(100),
        batch: 1_000,
    };
    // At 1_112, records appended before 1_012 (offsets 0..12) are older than 100 ms.
    assert_eq!(
        tier_out(db, &tier, (s, 0), &policy, 1_112).await.unwrap(),
        12
    );
    assert_eq!(in_db(db, s).await, (12..20).collect::<Vec<_>>());
    assert_eq!(
        offsets(db, &tier, s, 0, 100).await,
        (0..20).collect::<Vec<_>>()
    );
}

async fn a_crash_between_append_and_delete_leaves_no_duplicate(db: &dyn SqlGateway, s: &str) {
    let (_dir, tier) = segments("crash");
    fill(db, s, 30, 1_000).await;
    // The mover wrote 0..20 into segments, then died before deleting them from the database.
    let copied = fetch(db, (s, 0), 0, 20).await.unwrap();
    tier.append(&copied).unwrap();
    assert_eq!(in_db(db, s).await.len(), 30);
    assert_eq!(
        offsets(db, &tier, s, 0, 100).await,
        (0..30).collect::<Vec<_>>(),
        "read once"
    );
    let policy = TierPolicy {
        keep_records: 5,
        keep_age_ms: None,
        batch: 100,
    };
    assert_eq!(
        tier_out(db, &tier, (s, 0), &policy, 5_000).await.unwrap(),
        5
    );
    assert_eq!(
        in_db(db, s).await,
        (25..30).collect::<Vec<_>>(),
        "the copies went"
    );
    assert_eq!(
        offsets(db, &tier, s, 0, 100).await,
        (0..30).collect::<Vec<_>>()
    );
}

async fn retention_spans_both_tiers(db: &dyn SqlGateway, s: &str) {
    let (_dir, tier) = segments("ret");
    fill(db, s, 60, 1_000).await;
    let policy = TierPolicy {
        keep_records: 10,
        keep_age_ms: None,
        batch: 1_000,
    };
    tier_out(db, &tier, (s, 0), &policy, 5_000).await.unwrap();
    let before = tier.stats(s, 0).unwrap();
    let kept = Retention {
        max_age_ms: None,
        max_bytes: Some(2_500),
        compact: false,
    };
    let (deleted, swept) = sweep_spanning(db, Some(&tier), s, &kept, 5_000)
        .await
        .unwrap();
    assert_eq!(deleted, 0, "the database part fits");
    assert!(swept.segments > 0 && swept.segments < before.segments);
    let first = tier.stats(s, 0).unwrap().first_offset.unwrap();
    assert!(first > 0);
    // A group whose next record went with a segment goes on with the oldest kept.
    let read = offsets(db, &tier, s, 0, 1_000).await;
    assert_eq!(read.first(), Some(&first));
    assert_eq!(read.last(), Some(&59));
    let aged = Retention {
        max_age_ms: Some(10),
        max_bytes: None,
        compact: false,
    };
    // Every segment's newest record (and every database record) is older than 10 ms at 5_000.
    sweep_spanning(db, Some(&tier), s, &aged, 5_000)
        .await
        .unwrap();
    assert_eq!(tier.stats(s, 0).unwrap().segments, 0);
    assert_eq!(offsets(db, &tier, s, 0, 1_000).await, Vec::<u64>::new());
}

async fn scenario(db: Arc<dyn SqlGateway>, tag: &str) {
    moves_by_count_and_reads_span(db.as_ref(), &format!("count-{tag}")).await;
    a_group_moves_over_both(db.as_ref(), &format!("move-{tag}")).await;
    moves_by_age(db.as_ref(), &format!("age-{tag}")).await;
    a_crash_between_append_and_delete_leaves_no_duplicate(db.as_ref(), &format!("crash-{tag}"))
        .await;
    retention_spans_both_tiers(db.as_ref(), &format!("ret-{tag}")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segments_on_sqlite() {
    let file = std::env::temp_dir().join(format!("blok-tier-{}.sqlite", nanos()));
    let url = format!("sqlite://{}?mode=rwc", file.display());
    let store = SqlStore::connect(&url).await.unwrap();
    scenario(Arc::new(store), &format!("sq{}", nanos() % 1_000_000)).await;
    let _ = std::fs::remove_file(file);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segments_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    scenario(Arc::new(store), &format!("pg{}", nanos() % 1_000_000)).await;
}
