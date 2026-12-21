#![allow(unknown_lints, clippy::assert_is_empty)]
//! Ingest rate and query latency of `blok-logs` (ADR 0048 §The bar). Ignored by default:
//! `cargo test --release -p blok-logs --test bench -- --ignored --nocapture`
//! (`BLOK_LOGS_BENCH_LINES` sets the line count, 200000 by default).

#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::format_collect
)]

use std::time::Instant;

use blok_logs::{Config, Format, LogStore, Query};

const WORDS: [&str; 16] = [
    "order", "payment", "invoice", "user", "timeout", "retry", "cache", "queue", "webhook", "card",
    "declined", "shipped", "refund", "login", "session", "export",
];
const LEVELS: [&str; 4] = ["info", "info", "warn", "error"];
const APPS: [&str; 4] = ["shop", "billing", "auth", "mailer"];

fn line(i: u64, base_ms: u64) -> String {
    let w = |k: u64| WORDS[((i.wrapping_mul(2_654_435_761) >> k) % 16) as usize];
    format!(
        "{{\"tsMs\":{},\"level\":\"{}\",\"service\":\"{}\",\"msg\":\"{} {} {} for request {i}\",\"trace_id\":\"{:032x}\",\"run_id\":\"run-{}\",\"user\":\"u{}\"}}\n",
        base_ms + i,
        LEVELS[(i % 4) as usize],
        APPS[((i / 4) % 4) as usize],
        w(3),
        w(7),
        w(11),
        i / 10,
        i / 10,
        i % 1000
    )
}

#[test]
#[ignore = "benchmark: run with --release -- --ignored --nocapture"]
fn ingest_rate_and_query_p99() {
    let total: u64 = std::env::var("BLOK_LOGS_BENCH_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200_000);
    let dir = tempfile::tempdir().unwrap();
    let store = LogStore::open(Config::new(dir.path())).unwrap();
    let batch = 1000;
    let base_ms = 1_766_275_200_000;
    let bodies: Vec<String> = (0..total / batch)
        .map(|b| {
            (b * batch..(b + 1) * batch)
                .map(|i| line(i, base_ms))
                .collect()
        })
        .collect();
    let bytes: usize = bodies.iter().map(String::len).sum();

    let started = Instant::now();
    let mut acked = std::time::Duration::ZERO;
    for (n, body) in bodies.iter().enumerate() {
        let t = Instant::now();
        store
            .ingest_body("bench", Format::Ndjson, body.as_bytes())
            .unwrap();
        acked += t.elapsed();
        if n % 20 == 19 {
            store.index_pending("bench").unwrap();
        }
    }
    store.index_pending("bench").unwrap();
    let indexed = started.elapsed();
    let rate = |d: std::time::Duration| total as f64 / d.as_secs_f64();
    println!(
        "lines: {total} ({} MiB NDJSON), batches of {batch}, fsync per batch",
        bytes / (1024 * 1024)
    );
    println!(
        "ingest alone (parse, append, fsync): {:.0} lines/s",
        rate(acked)
    );
    println!(
        "ingest + index (all searchable):     {:.0} lines/s",
        rate(indexed)
    );
    println!(
        "disk: {} MiB",
        store.disk_usage("bench").unwrap() / (1024 * 1024)
    );

    let queries: Vec<Query> = vec![
        Query {
            text: "payment".into(),
            ..Query::default()
        },
        Query {
            text: r#""card declined""#.into(),
            ..Query::default()
        },
        Query {
            text: "refund AND NOT shipped".into(),
            ..Query::default()
        },
        Query {
            text: "level:error AND app:billing".into(),
            ..Query::default()
        },
        Query {
            trace_id: Some(format!("{:032x}", 4242)),
            ..Query::default()
        },
        Query {
            labels: vec![("user".into(), "u77".into())],
            ..Query::default()
        },
        Query {
            run_id: Some("run-1234".into()),
            ..Query::default()
        },
        Query {
            start_ns: Some((base_ms as i64 + 1000) * 1_000_000),
            end_ns: Some((base_ms as i64 + 2000) * 1_000_000),
            ..Query::default()
        },
        Query {
            text: "timeout OR retry".into(),
            levels: vec!["warn".into()],
            ..Query::default()
        },
        Query::default(),
    ];
    let mut latencies = Vec::new();
    for round in 0..50 {
        for query in &queries {
            let t = Instant::now();
            let hits = store.search("bench", query).unwrap();
            latencies.push(t.elapsed());
            if round == 0 {
                assert!(!hits.is_empty(), "{query:?}");
            }
        }
    }
    latencies.sort();
    let pct = |p: f64| latencies[((latencies.len() as f64 * p) as usize).min(latencies.len() - 1)];
    println!(
        "queries: {} (limit 100), p50 {:?}, p99 {:?}, max {:?}",
        latencies.len(),
        pct(0.50),
        pct(0.99),
        latencies[latencies.len() - 1]
    );
}
