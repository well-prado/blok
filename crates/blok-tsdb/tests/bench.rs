#![allow(unknown_lints, clippy::assert_is_empty)]
//! Ingest rate and bytes per sample on disk, on two synthetic workloads
//! (`cargo test -p blok-tsdb --release --test bench -- --ignored --nocapture`).
//!
//! - `jittery`: scrape times jitter by a few ms (every timestamp costs a delta-of-delta), gauges
//!   jump to a random value each scrape, counters grow by a random 0..5.
//! - `steady`: exact 15 s scrapes, gauges change every 20th scrape, counters grow by a random
//!   0..5 (closer to a quiet BLOK app's `/metrics`).

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::time::{Duration, Instant};

use blok_tsdb::{Labels, Matcher, Tsdb, TsdbOptions};

const T0: i64 = 1_766_275_200_000;
const SERIES: usize = 2_000;
const SCRAPES: usize = 1_440; // 6 h at 15 s

fn labels() -> Vec<Labels> {
    (0..SERIES)
        .map(|i| {
            let kind = if i % 3 == 0 { "gauge" } else { "counter" };
            [
                ("__name__", format!("blok_bench_{kind}")),
                ("team", format!("t{}", i % 4)),
                ("app", format!("app{}", i % 20)),
                ("instance", format!("r{}", i % 2)),
                ("id", i.to_string()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
        })
        .collect()
}

fn run(profile: &str, jittery: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let opts = TsdbOptions {
        flush_interval: Duration::from_secs(10),
        ..TsdbOptions::default()
    };
    let mut db = Tsdb::open(dir.path(), opts).unwrap();
    let labels = labels();
    let mut last = vec![0f64; SERIES];
    let mut rng = 0x1234_5678_u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let start = Instant::now();
    for s in 0..SCRAPES {
        let jitter = if jittery { (next() % 5) as i64 } else { 0 };
        let t = T0 + s as i64 * 15_000 + jitter;
        for (i, l) in labels.iter().enumerate() {
            let r = next();
            if i % 3 != 0 {
                last[i] += (r % 5) as f64;
            } else if jittery || s % 20 == 0 {
                last[i] = ((r % 1000) as f64) * 1024.0;
            }
            db.append(l, t, last[i]).unwrap();
        }
    }
    let elapsed = start.elapsed();
    let samples = SERIES * SCRAPES;
    db.persist_head().unwrap();
    db.compact().unwrap();
    let stats = db.stats();
    let q = Instant::now();
    let got = db
        .select(&[Matcher::eq("app", "app3")], T0, T0 + 6 * 3_600_000)
        .unwrap();
    let q = q.elapsed();
    println!(
        "{profile}: ingest {samples} samples in {elapsed:.2?} = {:.0} samples/s; \
         disk {} blocks, {} bytes = {:.3} bytes/sample; select app3 over 6 h: {} series in {q:.2?}",
        samples as f64 / elapsed.as_secs_f64(),
        stats.blocks,
        stats.block_bytes,
        stats.bytes_per_sample(),
        got.len(),
    );
    assert_eq!(stats.block_samples as usize, samples);
}

#[test]
#[ignore = "benchmark: run with --release --ignored --nocapture"]
fn bench_ingest_and_bytes_per_sample() {
    run("jittery", true);
    run("steady", false);
}
