//! `ctx.kv` latency (CLOUD-17, ADR 0050): p50 and p99 of `get` (served from the cache, and read
//! from the table), `set` (with its commit) and `incr`, measured two ways:
//!
//! - **store:** `SqlKv::call` in this process, the host's own cost;
//! - **node:** a Node.js handler in a real persistent worker timing each `await ctx.kv.*` call,
//!   the cost a node sees (worker protocol round trip included). With `BENCH_REDIS=host:port`
//!   the same handler times the same operations against Redis over a plain RESP socket.
//!
//! ```sh
//! BENCH_DSN=postgres://postgres@127.0.0.1:5432/kv BENCH_OPS=20000 BENCH_REDIS=127.0.0.1:6379 \
//!   cargo run --release -p blok-triggers --example kv_bench
//! ```
//!
//! `BENCH_DSN` defaults to a SQLite file in the temp folder. One client, one call at a time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::sync::Arc;
use std::time::Instant;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{KvOp, KvStore, NodeContext, NoopLogger};
use blok_store_sql::{SqlKv, SqlStore};
use blok_triggers::{LocalWorkerKind, PersistentLocalWorker};
use serde_json::{Value, json};

const HANDLER: &str = include_str!("kv_bench_node.mjs");

#[tokio::main]
async fn main() {
    let dsn = std::env::var("BENCH_DSN").unwrap_or_else(|_| {
        let path = std::env::temp_dir().join(format!("kv-bench-{}.sqlite", std::process::id()));
        format!("sqlite://{}?mode=rwc", path.display())
    });
    let ops: usize = std::env::var("BENCH_OPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let redis = std::env::var("BENCH_REDIS").ok();
    let store = Arc::new(SqlStore::connect(&dsn).await.expect("connect BENCH_DSN"));
    let kv = Arc::new(SqlKv::new(store, None, 100_000));
    kv.start(dsn.starts_with("postgres").then_some(dsn.as_str()));
    // The LISTEN connection turns the cache on: give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let db = if dsn.starts_with("postgres") {
        "postgres"
    } else {
        "sqlite"
    };
    for (op, stats) in store_bench(&kv, ops).await {
        println!(
            "{}",
            json!({ "db": db, "via": "store", "op": op, "ops": ops, "latency": stats })
        );
    }
    let out = node_bench(Arc::clone(&kv) as Arc<dyn KvStore>, ops, redis.as_deref()).await;
    for (system, rows) in out.as_object().unwrap() {
        for (op, stats) in rows.as_object().unwrap() {
            let db = if system == "redis" { "redis" } else { db };
            println!(
                "{}",
                json!({ "db": db, "via": "node", "op": op, "ops": ops, "latency": stats })
            );
        }
    }
}

/// Times each call of each operation in this process.
async fn store_bench(kv: &SqlKv, ops: usize) -> Vec<(&'static str, Value)> {
    let key = |i: usize| format!("bench:{}", i % 1000);
    let mut out = Vec::new();
    let mut times = Vec::with_capacity(ops);
    for i in 0..ops {
        let started = Instant::now();
        let op = KvOp::Set {
            key: key(i),
            value: json!({ "n": i, "name": "a value of some size" }),
            ttl_ms: None,
        };
        kv.call(op).await.unwrap();
        times.push(started.elapsed());
    }
    out.push(("set", stats(&mut times)));
    // The writes dropped their keys from the cache: one read each fills it again.
    for i in 0..1000 {
        kv.call(KvOp::Get {
            key: key(i),
            fresh: false,
        })
        .await
        .unwrap();
    }
    for (label, fresh) in [("get (cache)", false), ("get (table)", true)] {
        times.clear();
        for i in 0..ops {
            let started = Instant::now();
            kv.call(KvOp::Get { key: key(i), fresh }).await.unwrap();
            times.push(started.elapsed());
        }
        out.push((label, stats(&mut times)));
    }
    times.clear();
    for i in 0..ops {
        let started = Instant::now();
        let op = KvOp::Incr {
            key: format!("bench:counter:{}", i % 100),
            by: 1,
            ttl_ms: None,
        };
        kv.call(op).await.unwrap();
        times.push(started.elapsed());
    }
    out.push(("incr", stats(&mut times)));
    out
}

fn stats(times: &mut [std::time::Duration]) -> Value {
    times.sort();
    let at = |per_mille: usize| {
        let micros = times[(times.len() - 1) * per_mille / 1000].as_micros();
        Value::from(u64::try_from(micros).unwrap_or(u64::MAX)) // µs
    };
    json!({ "p50_us": at(500), "p99_us": at(990), "max_us": at(1000) })
}

/// Runs the bench handler once in a real Node.js worker with `ctx.kv` lent.
async fn node_bench(kv: Arc<dyn KvStore>, ops: usize, redis: Option<&str>) -> Value {
    let dir = std::env::temp_dir().join(format!("kv-bench-node-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bench.mjs");
    std::fs::write(&path, HANDLER).unwrap();
    let schema = || JsonSchema::object(std::collections::BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("bench/kv@1", schema(), schema());
    contract.effects = vec!["kv".to_owned()];
    let mut ctx = NodeContext::new(contract, Arc::new(NoopLogger));
    ctx.kv = Some(kv);
    let pool = PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::NodeJs.launch()), 1);
    let input = json!({ "ops": ops, "redis": redis });
    pool.execute("bench/kv@1", &path, &input, &ctx)
        .await
        .expect("bench handler")
}
