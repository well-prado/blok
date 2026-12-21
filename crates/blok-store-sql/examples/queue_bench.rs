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
//! `BENCH_PAYLOAD` bytes (256), `BENCH_RATE` messages per second in total (0, as fast as they go).
//! Prints one JSON line.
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
    let queue = format!("bench-{}", now_us());
    let started = Instant::now();
    let next = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..producers {
        let (store, next, queue, body) = (store.clone(), next.clone(), queue.clone(), body.clone());
        tasks.push(tokio::spawn(async move {
            produce(&store, &next, (&queue, &body), (messages, rate, started)).await;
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
    let elapsed = started.elapsed().as_secs_f64();
    latencies.sort_unstable();
    let pct = |p: f64| latencies[((latencies.len() as f64 - 1.0) * p) as usize] as f64 / 1_000.0;
    println!(
        "{}",
        json!({
            "system": "blok-queue-model-2-postgres",
            "messages": messages,
            "producers": producers,
            "consumers": consumers,
            "rate_per_s": rate,
            "seconds": elapsed,
            "throughput_per_s": messages as f64 / elapsed,
            "latency_ms": { "p50": pct(0.50), "p99": pct(0.99), "max": pct(1.0) },
        })
    );
    if let Ok(store) = Arc::try_unwrap(store) {
        store.close().await;
    }
}

/// Enqueues messages until `messages` are taken, each in its own committed transaction.
async fn produce(
    store: &SqlStore,
    next: &AtomicUsize,
    (queue, body): (&str, &str),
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
            id: format!("{queue}-{i}"),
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
