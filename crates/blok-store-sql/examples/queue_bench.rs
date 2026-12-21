//! CLOUD-5: durable publish-to-ack throughput and end-to-end latency of queue model 2 (ADR 0051)
//! on Postgres, the BLOK half of `docs/benchmarks/queues.md` (the `RabbitMQ` half is
//! `scripts/bench/rabbitmq_queue_bench.py`). Producers commit one message per transaction (a
//! durable publish), consumers claim by priority with `SKIP LOCKED` and acknowledge each message.
//!
//! ```text
//! BENCH_DSN=postgres://user@127.0.0.1:5432/db BLOK_DB_POOL_MAX=64 \
//!   cargo run --release -p blok-store-sql --example queue_bench
//! ```
//! Knobs: `BENCH_MESSAGES` (20000), `BENCH_PRODUCERS` (8), `BENCH_CONSUMERS` (8),
//! `BENCH_PAYLOAD` bytes (256), `BENCH_RATE` messages per second in total (0, as fast as they go),
//! `BENCH_QUEUE` (a fresh `bench-<µs>` name). Prints one JSON line.
//!
//! `BENCH_CONSUMERS=0` measures `blokctl serve --workers` instead of in-process consumers: the
//! bench only publishes to `BENCH_QUEUE`, whose workflow `serve` runs, and a trigger it adds to
//! `blok_dispatch` stamps each acknowledgement with `clock_timestamp()` in `bench_acks` (same
//! host, same clock), from which it reads the publish-to-ack latency.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blok_engine::{DispatchItem, DispatchStore};
use blok_store_sql::SqlStore;
use serde_json::json;

fn knob(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn now_us() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(since.as_micros()).unwrap()
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let dsn = std::env::var("BENCH_DSN").expect("BENCH_DSN names a Postgres database");
    let (messages, producers, consumers) = (
        knob("BENCH_MESSAGES", 20_000),
        knob("BENCH_PRODUCERS", 8),
        knob("BENCH_CONSUMERS", 8),
    );
    // 0 floods (closed loop: the latency is mostly the backlog's wait); N paces the producers to
    // N messages per second in total (open loop, below capacity: the system's own latency).
    let rate = knob("BENCH_RATE", 0);
    let body = "x".repeat(knob("BENCH_PAYLOAD", 256));
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let queue = std::env::var("BENCH_QUEUE").unwrap_or_else(|_| format!("bench-{}", now_us()));
    let external = (consumers == 0).then(|| dsn.clone());
    if let Some(dsn) = &external {
        stamp_acks(dsn).await;
    }
    let (started, started_us) = (Instant::now(), now_us());
    // Message ids start with it, so runs on one queue never collide.
    let tag = format!("{queue}-{started_us}");
    let next = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..producers {
        let (store, next, queue, body) = (store.clone(), next.clone(), queue.clone(), body.clone());
        let tag = tag.clone();
        tasks.push(tokio::spawn(async move {
            produce(
                &store,
                &next,
                (&queue, &tag, &body),
                (messages, rate, started),
            )
            .await;
            Vec::new()
        }));
    }
    let acked = Arc::new(AtomicUsize::new(0));
    for c in 0..consumers {
        let (store, acked, queue) = (store.clone(), acked.clone(), queue.clone());
        tasks.push(tokio::spawn(async move {
            consume(&store, &acked, &queue, (format!("bench-w{c}"), messages)).await
        }));
    }
    let mut latencies: Vec<u64> = Vec::with_capacity(messages);
    for task in tasks {
        latencies.extend(task.await.unwrap());
    }
    let mut elapsed = started.elapsed().as_secs_f64();
    if let Some(dsn) = &external {
        let last_us;
        (latencies, last_us) = acked_by_serve(dsn, &tag, messages).await;
        elapsed = last_us.saturating_sub(started_us) as f64 / 1e6;
    }
    let system = if external.is_some() {
        "blok-serve-workers-postgres"
    } else {
        "blok-queue-model-2-postgres"
    };
    report(
        system,
        (messages, producers, consumers, rate),
        elapsed,
        latencies,
    );
    if let Ok(store) = Arc::try_unwrap(store) {
        store.close().await;
    }
}

/// Prints the run's one JSON line.
fn report(
    system: &str,
    (messages, producers, consumers, rate): (usize, usize, usize, usize),
    elapsed: f64,
    mut latencies: Vec<u64>,
) {
    latencies.sort_unstable();
    let pct = |p: f64| latencies[((latencies.len() as f64 - 1.0) * p) as usize] as f64 / 1_000.0;
    println!(
        "{}",
        json!({
            "system": system,
            "messages": messages,
            "producers": producers,
            "consumers": consumers,
            "rate_per_s": rate,
            "seconds": elapsed,
            "throughput_per_s": messages as f64 / elapsed,
            "latency_ms": { "p50": pct(0.50), "p99": pct(0.99), "max": pct(1.0) },
        })
    );
}

/// Enqueues messages until `messages` are taken, each in its own committed transaction.
async fn produce(
    store: &SqlStore,
    next: &AtomicUsize,
    (queue, tag, body): (&str, &str, &str),
    (messages, rate, started): (usize, usize, Instant),
) {
    loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= messages {
            return;
        }
        if rate > 0 {
            let due = started + Duration::from_secs_f64(i as f64 / rate as f64);
            tokio::time::sleep_until(due.into()).await;
        }
        let item = DispatchItem {
            id: format!("{tag}-{i}"),
            queue: queue.to_owned(),
            payload: json!({ "body": body, "sentUs": now_us() }),
            created_at_ms: now_us() / 1_000,
            ..DispatchItem::default()
        };
        store.enqueue(&item).await.unwrap();
    }
}

/// Claims and acknowledges until every message is acknowledged; each message's publish-to-ack
/// latency in microseconds.
async fn consume(
    store: &SqlStore,
    acked: &AtomicUsize,
    queue: &str,
    (worker, messages): (String, usize),
) -> Vec<u64> {
    let mut latencies = Vec::new();
    while acked.load(Ordering::Relaxed) < messages {
        let now_ms = now_us() / 1_000;
        let Some(item) = store
            .claim_ranked(queue, &worker, 30_000, now_ms)
            .await
            .unwrap()
        else {
            tokio::time::sleep(Duration::from_millis(1)).await;
            continue;
        };
        store.complete(&item.id, &worker).await.unwrap();
        let sent = item.payload["sentUs"].as_u64().unwrap();
        latencies.push(now_us().saturating_sub(sent));
        acked.fetch_add(1, Ordering::Relaxed);
    }
    latencies
}

/// Records when `serve` acknowledges each message: a row trigger on `blok_dispatch` that stamps
/// the moment a message turns `completed`.
async fn stamp_acks(dsn: &str) {
    use sqlx::Connection;
    let mut conn = sqlx_postgres::PgConnection::connect(dsn).await.unwrap();
    for sql in [
        "CREATE TABLE IF NOT EXISTS bench_acks (id TEXT PRIMARY KEY, done_us BIGINT NOT NULL)",
        "CREATE OR REPLACE FUNCTION bench_ack() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO bench_acks VALUES (NEW.id,
             (EXTRACT(EPOCH FROM clock_timestamp()) * 1000000)::BIGINT) ON CONFLICT DO NOTHING;
         RETURN NULL; END $$",
        "DROP TRIGGER IF EXISTS bench_ack ON blok_dispatch",
        "CREATE TRIGGER bench_ack AFTER UPDATE OF status ON blok_dispatch FOR EACH ROW
         WHEN (NEW.status = 'completed') EXECUTE FUNCTION bench_ack()",
    ] {
        sqlx::raw_sql(sql).execute(&mut conn).await.unwrap();
    }
}

/// Waits until `serve` has acknowledged every message whose id starts with `tag`, then reads each
/// one's publish-to-ack latency in microseconds, and when the last one was acknowledged.
async fn acked_by_serve(dsn: &str, tag: &str, messages: usize) -> (Vec<u64>, u64) {
    use sqlx::{Connection, Row};
    let mut conn = sqlx_postgres::PgConnection::connect(dsn).await.unwrap();
    let ids = format!("{tag}-%");
    loop {
        let row = sqlx::query("SELECT count(*) FROM bench_acks WHERE id LIKE $1")
            .bind(&ids)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        if row.get::<i64, _>(0) as usize >= messages {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let sql = "SELECT a.done_us, a.done_us - (d.payload_json::jsonb ->> 'sentUs')::BIGINT
               FROM bench_acks a JOIN blok_dispatch d ON d.id = a.id WHERE a.id LIKE $1";
    let rows = sqlx::query(sql)
        .bind(&ids)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    let last = rows.iter().map(|r| r.get::<i64, _>(0)).max().unwrap_or(0) as u64;
    (
        rows.iter()
            .map(|r| r.get::<i64, _>(1).max(0) as u64)
            .collect(),
        last,
    )
}
