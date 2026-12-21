#![allow(unknown_lints, clippy::assert_is_empty)]
//! Property-style round-trip of the Gorilla chunk encoding over random data.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use blok_tsdb::chunk::{ChunkEncoder, decode_chunk, encode_chunks};
use blok_tsdb::{Sample, downsample_samples, is_stale, stale_nan};

/// xorshift64*: a small deterministic generator, so a failing seed can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn value(rng: &mut Rng, prev: f64) -> f64 {
    match rng.below(10) {
        0 => f64::from_bits(rng.next()),
        1 => stale_nan(),
        2 => f64::NAN,
        3 => [f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0][rng.below(4) as usize],
        4 | 5 => prev,
        6 | 7 => prev + rng.below(1000) as f64,
        _ => (rng.below(1 << 20) as f64) / 7.0,
    }
}

fn timestamps(rng: &mut Rng, n: usize) -> Vec<i64> {
    let mut t = rng.next() as i64 >> rng.below(40);
    let step = rng.below(120_000) as i64 + 1;
    (0..n)
        .map(|_| {
            t = t.wrapping_add(match rng.below(6) {
                0 => rng.next() as i64,
                1 => -(rng.below(1 << 30) as i64),
                2 => step + rng.below(5_000) as i64,
                _ => step,
            });
            t
        })
        .collect()
}

fn same(a: &[Sample], b: &[Sample]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.0 == y.0 && x.1.to_bits() == y.1.to_bits())
}

#[test]
fn random_chunks_round_trip_bit_for_bit() {
    for seed in 1..=2_000u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let n = rng.below(121) as usize;
        let ts = timestamps(&mut rng, n);
        let mut prev = 0.0;
        let samples: Vec<Sample> = ts
            .into_iter()
            .map(|t| {
                prev = value(&mut rng, prev);
                (t, prev)
            })
            .collect();
        let mut enc = ChunkEncoder::new();
        for &(t, v) in &samples {
            enc.append(t, v);
        }
        let decoded = decode_chunk(&enc.finish()).unwrap();
        assert!(same(&samples, &decoded), "seed {seed}");
    }
}

#[test]
fn extreme_timestamps_and_values_round_trip() {
    let samples = vec![
        (i64::MIN, f64::MIN),
        (i64::MAX, f64::MAX),
        (0, f64::MIN_POSITIVE),
        (i64::MIN + 1, stale_nan()),
        (-1, -0.0),
    ];
    let mut enc = ChunkEncoder::new();
    for &(t, v) in &samples {
        enc.append(t, v);
    }
    let decoded = decode_chunk(&enc.finish()).unwrap();
    assert!(same(&samples, &decoded));
    assert!(is_stale(decoded[3].1));
}

#[test]
fn a_regular_counter_compresses_to_about_one_to_two_bytes_a_sample() {
    let samples: Vec<Sample> = (0..120)
        .map(|i| (1_700_000_000_000 + i * 15_000, (i * 3) as f64))
        .collect();
    let chunks = encode_chunks(&samples, 120);
    assert_eq!(chunks.len(), 1);
    let bytes = chunks[0].bytes.len();
    assert!(bytes < 2 * 120, "{bytes} bytes for 120 samples");
    assert!(same(&samples, &decode_chunk(&chunks[0].bytes).unwrap()));
}

#[test]
fn corrupt_chunks_fail_without_panicking() {
    let mut rng = Rng(42);
    for _ in 0..500 {
        let len = rng.below(40) as usize;
        let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let _ = decode_chunk(&data);
    }
}

#[test]
fn downsampling_keeps_the_last_sample_of_each_bucket() {
    let samples = vec![
        (0, 1.0),
        (60_000, 2.0),
        (299_999, 3.0),
        (300_000, 4.0),
        (900_000, 5.0),
    ];
    assert_eq!(
        downsample_samples(&samples, 300_000),
        vec![(299_999, 3.0), (300_000, 4.0), (900_000, 5.0)]
    );
}
