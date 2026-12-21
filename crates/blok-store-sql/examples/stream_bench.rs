//! CLOUD-9: throughput of the streams' file-segment tier, the BLOK half of
//! `docs/benchmarks/streams.md` (the Kafka half is `scripts/bench/streams_vs_kafka.sh`).
//!
//! It measures, on one partition:
//! - `segment_write`: records appended to segment files in batches of `BENCH_BATCH`, with the
//!   fsync policy `BENCH_FSYNC` (`always`: one fsync per batch; `never`).
//! - `segment_read`: the same records read back by offset, `BENCH_BATCH` at a time.
//! - `db_append`: `stream/append@1`'s path (one record per transaction) on the database
//!   `BENCH_DSN` (default: a SQLite file), for `BENCH_DB_RECORDS` records.
//! - `db_append_batch`: `stream/append-batch@1`'s path, `BENCH_PRODUCERS` producers each committing
//!   `BENCH_BATCH` records per transaction, `BENCH_BATCH_RECORDS` records in all, on a stream
//!   with one partition per producer.
//! - `tier_out`: the older half of them moved from the database into segments.
//! - `spanning_read`: all of them read back by offset across both tiers.
//!
//! ```text
//! BENCH_FSYNC=always cargo run --release -p blok-store-sql --example stream_bench
//! ```
//! Knobs: `BENCH_RECORDS` (1000000), `BENCH_PAYLOAD` value bytes (100), `BENCH_BATCH` (1000),
//! `BENCH_FSYNC` (always), `BENCH_DB_RECORDS` (20000), `BENCH_BATCH_RECORDS`
//! (500000), `BENCH_PRODUCERS` (1), `BENCH_DIR` (a temp folder, deleted).
//! Prints one JSON line per measure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::sync::Arc;
use std::time::Instant;

use blok_engine::streams::{Append, StreamRecord, append, append_batch, register};
use blok_engine::streams_tier::{SegmentTier, TierPolicy, fetch_spanning, tier_out};
use blok_store_sql::{FsyncPolicy, SegmentConfig, SegmentStore, SqlStore};
use serde_json::json;

fn knob(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn report(
    measure: &str,
    records: usize,
    bytes: usize,
    started: Instant,
    extra: &serde_json::Value,
) {
    let secs = started.elapsed().as_secs_f64();
    let line = json!({
        "measure": measure,
        "records": records,
        "seconds": (secs * 1000.0).round() / 1000.0,
        "recordsPerSec": (records as f64 / secs).round(),
        "mbPerSec": ((bytes as f64 / secs / 1_048_576.0) * 10.0).round() / 10.0,
        "settings": extra,
    });
    println!("{line}");
}

fn record(offset: u64, pad: &str) -> StreamRecord {
    StreamRecord {
        stream: "bench".into(),
        partition: 0,
        offset,
        id: format!("r{offset}"),
        key: None,
        value: json!(pad),
        appended_at_ms: offset,
    }
}

fn segments(dir: &std::path::Path, fsync: FsyncPolicy) -> SegmentStore {
    let config = SegmentConfig {
        fsync,
        ..SegmentConfig::default()
    };
    SegmentStore::open(dir, config).unwrap()
}

fn file_tier(dir: &std::path::Path, fsync: FsyncPolicy, settings: &serde_json::Value) {
    let records = knob("BENCH_RECORDS", 1_000_000);
    let batch = knob("BENCH_BATCH", 1_000);
    let payload = knob("BENCH_PAYLOAD", 100);
    // A JSON string of `payload` bytes, quotes included.
    let pad = "x".repeat(payload.saturating_sub(2));
    let store = segments(&dir.join("files"), fsync);
    let started = Instant::now();
    let mut buffer = Vec::with_capacity(batch);
    for offset in 0..records as u64 {
        buffer.push(record(offset, &pad));
        if buffer.len() == batch {
            store.append(&buffer).unwrap();
            buffer.clear();
        }
    }
    store.append(&buffer).unwrap();
    report(
        "segment_write",
        records,
        records * payload,
        started,
        settings,
    );
    let disk = store.stats("bench", 0).unwrap().bytes as usize;
    drop(store);
    let store = segments(&dir.join("files"), fsync);
    let started = Instant::now();
    let (mut from, mut read) = (0, 0);
    loop {
        let got = store.read("bench", 0, from, batch).unwrap();
        let Some(last) = got.last() else { break };
        from = last.offset + 1;
        read += got.len();
    }
    assert_eq!(read, records);
    let extra = json!({ "settings": settings, "diskBytes": disk });
    report("segment_read", records, records * payload, started, &extra);
}

async fn db_tier(dir: &std::path::Path, fsync: FsyncPolicy, settings: &serde_json::Value) {
    let records = knob("BENCH_DB_RECORDS", 20_000);
    let batch = knob("BENCH_BATCH", 1_000);
    let payload = knob("BENCH_PAYLOAD", 100);
    let dsn = std::env::var("BENCH_DSN")
        .unwrap_or_else(|_| format!("sqlite://{}?mode=rwc", dir.join("bench.sqlite").display()));
    let db = SqlStore::connect(&dsn).await.unwrap();
    let stream = format!("bench{}", std::process::id());
    register(&db, &stream, 1, 0).await.unwrap();
    let value = json!("x".repeat(payload.saturating_sub(2)));
    let started = Instant::now();
    for i in 0..records {
        let a = Append {
            stream: &stream,
            id: &format!("r{i}"),
            key: None,
            partition: Some(0),
            value: &value,
            now_ms: i as u64,
        };
        append(&db, &a).await.unwrap();
    }
    let backend = if dsn.starts_with("postgres") {
        "postgres"
    } else {
        "sqlite"
    };
    let extra = json!({ "db": backend, "settings": settings });
    report("db_append", records, records * payload, started, &extra);
    let tier = segments(&dir.join("tiered"), fsync);
    // Half moves, so the spanning read crosses from segments into the database.
    let policy = TierPolicy {
        keep_records: (records / 2) as u64,
        keep_age_ms: None,
        batch: batch as u32,
    };
    let started = Instant::now();
    let moved = tier_out(&db, &tier, (&stream, 0), &policy, u64::MAX)
        .await
        .unwrap();
    let moved = moved as usize;
    assert_eq!(moved, records - records / 2);
    report("tier_out", moved, moved * payload, started, &extra);
    let started = Instant::now();
    let (mut from, mut read) = (0, 0);
    loop {
        let got = fetch_spanning(&db, Some(&tier), (&stream, 0), from, batch as u32)
            .await
            .unwrap();
        let Some(last) = got.last() else { break };
        from = last.offset + 1;
        read += got.len();
    }
    assert_eq!(read, records);
    report("spanning_read", records, records * payload, started, &extra);
    db.close().await;
}

async fn db_batches(dir: &std::path::Path, settings: &serde_json::Value) {
    let producers = knob("BENCH_PRODUCERS", 1).max(1);
    let batch = knob("BENCH_BATCH", 1_000);
    let payload = knob("BENCH_PAYLOAD", 100);
    let batches = knob("BENCH_BATCH_RECORDS", 500_000) / batch / producers;
    let dsn = std::env::var("BENCH_DSN")
        .unwrap_or_else(|_| format!("sqlite://{}?mode=rwc", dir.join("batch.sqlite").display()));
    let db = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let stream = format!("batch{}", std::process::id());
    register(db.as_ref(), &stream, producers as u32, 0)
        .await
        .unwrap();
    let value = json!("x".repeat(payload.saturating_sub(2)));
    let started = Instant::now();
    let tasks: Vec<_> = (0..producers)
        .map(|p| {
            let (db, stream, value) = (Arc::clone(&db), stream.clone(), value.clone());
            tokio::spawn(async move {
                for b in 0..batches {
                    let ids: Vec<String> = (0..batch).map(|n| format!("{p}-{b}-{n}")).collect();
                    let records: Vec<Append<'_>> = ids
                        .iter()
                        .map(|id| Append {
                            stream: &stream,
                            id,
                            key: None,
                            partition: Some(p as u32),
                            value: &value,
                            now_ms: 1,
                        })
                        .collect();
                    let done = append_batch(db.as_ref(), &stream, &records, 1).await;
                    assert_eq!(done.unwrap(), batch as u64);
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    let records = batches * batch * producers;
    let extra = json!({ "producers": producers, "settings": settings });
    report(
        "db_append_batch",
        records,
        records * payload,
        started,
        &extra,
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let fsync = FsyncPolicy::parse(&std::env::var("BENCH_FSYNC").unwrap_or_default()).unwrap();
    let dir = std::env::var("BENCH_DIR").map_or_else(
        |_| std::env::temp_dir().join(format!("blok-stream-bench-{}", std::process::id())),
        std::path::PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    let settings = json!({
        "fsync": format!("{fsync:?}"),
        "payload": knob("BENCH_PAYLOAD", 100),
        "batch": knob("BENCH_BATCH", 1_000),
    });
    file_tier(&dir, fsync, &settings);
    db_tier(&dir, fsync, &settings).await;
    db_batches(&dir, &settings).await;
    let _ = std::fs::remove_dir_all(&dir);
}
