#![allow(unknown_lints, clippy::assert_is_empty)]
//! The store end to end: WAL recovery, block cut and reopen, compaction, retention,
//! downsampling, tenancy and the series cap.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::time::Duration;

use blok_tsdb::{IngestReport, Labels, MatchOp, Matcher, Tsdb, TsdbError, TsdbOptions, is_stale};
use tempfile::TempDir;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const T0: i64 = 1_766_275_200_000; // 2025-12-21T00:00:00Z, aligned to 2 h

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn series(name: &str, team: &str, app: &str) -> Labels {
    labels(&[("__name__", name), ("team", team), ("app", app)])
}

/// Options for tests: flushes only when asked, never maintains by itself.
fn opts() -> TsdbOptions {
    TsdbOptions {
        flush_interval: Duration::from_hours(1),
        ..TsdbOptions::default()
    }
}

fn values(db: &Tsdb, name: &str) -> Vec<(i64, f64)> {
    let m = [Matcher::eq("__name__", name)];
    let mut out = db.select(&m, i64::MIN, i64::MAX).unwrap();
    assert!(out.len() <= 1, "{out:?}");
    out.pop().map(|s| s.samples).unwrap_or_default()
}

/// A crash: the store is dropped without running `Drop` (nothing more reaches the WAL).
fn kill(db: Tsdb) {
    std::mem::forget(db);
}

#[test]
fn a_crash_loses_only_what_was_appended_after_the_last_flush() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let s = series("up", "t1", "a1");
    for i in 0..10 {
        db.append(&s, T0 + i * 1000, i as f64).unwrap();
    }
    db.flush().unwrap();
    for i in 10..20 {
        db.append(&s, T0 + i * 1000, i as f64).unwrap();
    }
    kill(db);
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    let got = values(&db, "up");
    assert_eq!(got.len(), 10);
    assert_eq!(got.last(), Some(&(T0 + 9000, 9.0)));
}

#[test]
fn a_zero_flush_interval_keeps_every_append_across_a_crash() {
    let dir = TempDir::new().unwrap();
    let o = TsdbOptions {
        flush_interval: Duration::ZERO,
        ..opts()
    };
    let mut db = Tsdb::open(dir.path(), o.clone()).unwrap();
    for i in 0..50 {
        db.append(&series("up", "t1", "a1"), T0 + i, 1.0).unwrap();
    }
    kill(db);
    assert_eq!(values(&Tsdb::open(dir.path(), o).unwrap(), "up").len(), 50);
}

#[test]
fn a_torn_wal_tail_is_dropped_and_appends_continue_after_it() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    db.append(&series("up", "t1", "a1"), T0, 1.0).unwrap();
    db.close().unwrap();
    // A crash in the middle of a write leaves half a frame.
    let wal = dir.path().join("wal");
    let mut bytes = std::fs::read(&wal).unwrap();
    bytes.extend_from_slice(&[200, 0, 0, 0, 1, 2]);
    std::fs::write(&wal, bytes).unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    db.append(&series("up", "t1", "a1"), T0 + 1, 2.0).unwrap();
    db.close().unwrap();
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    assert_eq!(values(&db, "up"), vec![(T0, 1.0), (T0 + 1, 2.0)]);
}

fn fill(db: &mut Tsdb, from: i64, to: i64, step: i64) {
    let a = series("req_total", "t1", "a1");
    let b = series("mem_bytes", "t1", "a1");
    let mut t = from;
    while t < to {
        db.append(&a, t, ((t - T0) / 1000) as f64).unwrap();
        db.append(&b, t, (t % 7_777) as f64 * 1.5).unwrap();
        t += step;
    }
}

#[test]
fn the_head_is_cut_into_2h_blocks_that_survive_a_reopen() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    fill(&mut db, T0, T0 + 5 * HOUR, 30_000);
    // Cut when the head spans 1.5 ranges past a block start: [T0, T0+2h) and [T0+2h, T0+4h).
    let stats = db.stats();
    assert_eq!(stats.blocks, 1, "{stats:?}");
    assert_eq!(db.blocks()[0].mint, T0);
    assert_eq!(db.blocks()[0].maxt, T0 + 2 * HOUR);
    let before = db.select(&[], i64::MIN, i64::MAX).unwrap();
    assert_eq!(before[0].samples.len(), 600);
    // Older than the newest block: refused.
    assert!(
        !db.append(&series("req_total", "t1", "a1"), T0, 1.0)
            .unwrap()
    );
    db.close().unwrap();
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    assert_eq!(db.select(&[], i64::MIN, i64::MAX).unwrap(), before);
    assert!(db.stats().bytes_per_sample() > 0.0);
    // The WAL holds only what the head still has (after T0+2h).
    assert!(db.stats().head_samples < 2 * 600);
}

#[test]
fn select_reads_only_the_range_across_blocks_and_head() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    fill(&mut db, T0, T0 + 5 * HOUR, 60_000);
    let m = [Matcher::eq("__name__", "req_total")];
    let got = db
        .select(&m, T0 + 2 * HOUR - MIN, T0 + 2 * HOUR + MIN)
        .unwrap();
    assert_eq!(got.len(), 1);
    let ts: Vec<i64> = got[0].samples.iter().map(|s| s.0).collect();
    assert_eq!(
        ts,
        vec![T0 + 2 * HOUR - MIN, T0 + 2 * HOUR, T0 + 2 * HOUR + MIN]
    );
}

#[test]
fn compaction_merges_adjacent_blocks_and_keeps_every_sample() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    fill(&mut db, T0, T0 + 8 * HOUR, 30_000);
    db.persist_head().unwrap();
    let before = db.select(&[], i64::MIN, i64::MAX).unwrap();
    assert_eq!(db.stats().blocks, 4);
    let merges = db.compact().unwrap();
    assert_eq!(merges, 1, "{:?}", db.blocks());
    let metas = db.blocks();
    assert_eq!(metas.len(), 2);
    assert_eq!(
        (metas[0].mint, metas[0].maxt, metas[0].level),
        (T0, T0 + 6 * HOUR, 2)
    );
    assert_eq!(metas[0].sources.len(), 3);
    assert_eq!(db.select(&[], i64::MIN, i64::MAX).unwrap(), before);
    drop(db);
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    assert_eq!(db.stats().blocks, 2);
    assert_eq!(db.select(&[], i64::MIN, i64::MAX).unwrap(), before);
}

#[test]
fn a_crash_after_a_compaction_wrote_its_block_keeps_the_data_once() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    fill(&mut db, T0, T0 + 6 * HOUR, 60_000);
    db.persist_head().unwrap();
    let before = db.select(&[], i64::MIN, i64::MAX).unwrap();
    let blocks = dir.path().join("blocks");
    let saved = TempDir::new().unwrap();
    let names: Vec<_> = std::fs::read_dir(&blocks)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    for n in &names {
        copy_dir(&blocks.join(n), &saved.path().join(n));
    }
    db.compact().unwrap();
    db.close().unwrap();
    // Put the sources back, as if the crash hit before they were deleted, plus a half block.
    for n in &names {
        copy_dir(&saved.path().join(n), &blocks.join(n));
    }
    std::fs::create_dir_all(blocks.join(".tmp-b9999999999")).unwrap();
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    assert_eq!(db.stats().blocks, 1);
    assert_eq!(db.select(&[], i64::MIN, i64::MAX).unwrap(), before);
    assert!(!blocks.join(".tmp-b9999999999").exists());
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

#[test]
fn retention_deletes_whole_blocks_past_it() {
    let dir = TempDir::new().unwrap();
    let o = TsdbOptions {
        retention_ms: 4 * HOUR,
        downsample_after_ms: None,
        ..opts()
    };
    let mut db = Tsdb::open(dir.path(), o).unwrap();
    fill(&mut db, T0, T0 + 6 * HOUR, 60_000);
    db.persist_head().unwrap();
    assert_eq!(db.stats().blocks, 3);
    // now = T0+8h: blocks ending at or before T0+4h go.
    assert_eq!(db.apply_retention(T0 + 8 * HOUR).unwrap(), 2);
    let left = values(&db, "req_total");
    assert_eq!(left.first().unwrap().0, T0 + 4 * HOUR);
    assert_eq!(db.stats().blocks, 1);
}

#[test]
fn downsampling_keeps_the_last_sample_per_5_minutes_of_old_blocks() {
    let dir = TempDir::new().unwrap();
    let o = TsdbOptions {
        downsample_after_ms: Some(HOUR),
        compaction_ranges_ms: vec![],
        ..opts()
    };
    let mut db = Tsdb::open(dir.path(), o).unwrap();
    fill(&mut db, T0, T0 + 4 * HOUR, 15_000);
    db.persist_head().unwrap();
    let raw = values(&db, "req_total");
    let report = db.maintain(T0 + 3 * HOUR + 30 * MIN).unwrap();
    assert_eq!(report.downsampled, 1);
    let metas = db.blocks();
    assert_eq!(metas[0].resolution_ms, 5 * MIN);
    assert_eq!(metas[1].resolution_ms, 0);
    let got = values(&db, "req_total");
    let (old, new): (Vec<_>, Vec<_>) = got.iter().partition(|s| s.0 < T0 + 2 * HOUR);
    assert_eq!(old.len(), 24); // 2 h / 5 min
    for (t, v) in &old {
        assert_eq!((t + 15_000) % (5 * MIN), 0, "last sample of its bucket");
        assert!(raw.contains(&(*t, *v)));
    }
    assert_eq!(new.len(), 480);
    assert_eq!(db.stats().block_samples, 2 * (24 + 480));
}

#[test]
fn every_series_needs_team_and_app() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let err = db
        .append(&labels(&[("__name__", "up"), ("team", "t1")]), T0, 1.0)
        .unwrap_err();
    assert_eq!(err.code(), "missing_tenant_label");
    let err = db
        .ingest_scrape("up 1\n", &labels(&[("app", "a")]), T0)
        .unwrap_err();
    assert!(matches!(err, TsdbError::MissingTenant("team")));
}

#[test]
fn the_series_cap_refuses_new_series_of_a_full_team_only() {
    let dir = TempDir::new().unwrap();
    let mut o = opts();
    o.max_series_per_team = 2;
    o.team_series_limits.insert("big".to_owned(), 10);
    let mut db = Tsdb::open(dir.path(), o).unwrap();
    db.append(&series("a", "t1", "x"), T0, 1.0).unwrap();
    db.append(&series("b", "t1", "x"), T0, 1.0).unwrap();
    let err = db.append(&series("c", "t1", "x"), T0, 1.0).unwrap_err();
    assert_eq!(err.code(), "series_limit");
    // Existing series of the full team keep flowing; other teams are not affected.
    assert!(db.append(&series("a", "t1", "x"), T0 + 1, 2.0).unwrap());
    db.append(&series("c", "t2", "x"), T0, 1.0).unwrap();
    let target = labels(&[("team", "big"), ("app", "y")]);
    let body = (0..12).fold(String::new(), |acc, i| acc + &format!("m{i} 1\n"));
    let report = db.ingest_scrape(&body, &target, T0).unwrap();
    assert_eq!((report.appended, report.series_limited), (10, 2));
}

#[test]
fn scrape_ingest_adds_target_labels_that_the_app_cannot_override() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let target = labels(&[
        ("team", "t1"),
        ("app", "shop"),
        ("job", "blok"),
        ("instance", "r1"),
    ]);
    let body = "blok_workflow_runs_total{service=\"gw\",team=\"evil\"} 3\nblok_up 1\n";
    let report = db.ingest_scrape(body, &target, T0).unwrap();
    assert_eq!(
        report,
        IngestReport {
            appended: 2,
            ..IngestReport::default()
        }
    );
    let got = db
        .select(
            &[Matcher::eq("__name__", "blok_workflow_runs_total")],
            T0,
            T0,
        )
        .unwrap();
    assert_eq!(got[0].labels.get("team").unwrap(), "t1");
    assert_eq!(got[0].labels.get("exported_team").unwrap(), "evil");
    assert_eq!(got[0].labels.get("instance").unwrap(), "r1");
    assert_eq!(
        db.team("evil").select(&[], i64::MIN, i64::MAX).unwrap(),
        vec![]
    );
}

#[test]
fn a_series_that_leaves_its_target_gets_a_staleness_marker() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let target = labels(&[("team", "t1"), ("app", "a1")]);
    db.ingest_scrape("x 1\ny 1\n", &target, T0).unwrap();
    let r = db.ingest_scrape("x 2\n", &target, T0 + 30_000).unwrap();
    assert_eq!(r.stale_markers, 1);
    let y = values(&db, "y");
    assert_eq!(y.len(), 2);
    assert!(is_stale(y[1].1));
    // Only once.
    let r = db.ingest_scrape("x 3\n", &target, T0 + 60_000).unwrap();
    assert_eq!(r.stale_markers, 0);
}

#[test]
fn a_scrape_that_does_not_parse_stores_nothing() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let target = labels(&[("team", "t1"), ("app", "a1")]);
    assert!(db.ingest_scrape("x 1\ny{ 1\n", &target, T0).is_err());
    assert_eq!(db.stats().head_samples, 0);
}

#[test]
fn team_views_and_label_queries_stay_inside_their_team() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    db.append(&series("up", "t1", "a1"), T0, 1.0).unwrap();
    db.append(&series("up", "t1", "a2"), T0, 1.0).unwrap();
    let mut other = series("up", "t2", "b1");
    other.insert("secret".to_owned(), "yes".to_owned());
    db.append(&other, T0, 1.0).unwrap();
    let t1 = db.team("t1");
    assert_eq!(t1.select(&[], T0, T0).unwrap().len(), 2);
    assert_eq!(t1.label_values("app", &[]), vec!["a1", "a2"]);
    assert_eq!(t1.label_names(&[]), vec!["__name__", "app", "team"]);
    // A matcher on another team still sees nothing.
    assert!(t1.series(&[Matcher::eq("team", "t2")], T0, T0).is_empty());
    assert_eq!(db.label_values("team", &[]), vec!["t1", "t2"]);
}

#[test]
fn matchers_follow_prometheus_semantics() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    for (name, code) in [("runs", "ok"), ("runs", "card_declined"), ("runs", "")] {
        let mut l = series(name, "t1", "a1");
        if !code.is_empty() {
            l.insert("code".to_owned(), code.to_owned());
        }
        db.append(&l, T0, 1.0).unwrap();
    }
    let count = |m: Vec<Matcher>| db.series(&m, T0, T0).len();
    let m = |op, v: &str| Matcher::new(op, "code", v).unwrap();
    assert_eq!(count(vec![m(MatchOp::Eq, "ok")]), 1);
    assert_eq!(count(vec![m(MatchOp::Neq, "ok")]), 2);
    assert_eq!(count(vec![m(MatchOp::Eq, "")]), 1, "absent label is empty");
    assert_eq!(count(vec![m(MatchOp::Re, "card")]), 0, "anchored");
    assert_eq!(count(vec![m(MatchOp::Re, "card.*|ok")]), 2);
    assert_eq!(count(vec![m(MatchOp::Nre, ".+")]), 1);
    assert_eq!(count(vec![m(MatchOp::Re, ".*")]), 3);
    assert!(Matcher::new(MatchOp::Re, "code", "(").is_err());
}

#[test]
fn out_of_order_samples_are_counted_and_dropped() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    let s = series("up", "t1", "a1");
    let r = db
        .append_batch([
            (&s, T0 + 10, 1.0),
            (&s, T0 + 5, 2.0),
            (&s, T0 + 10, 3.0),
            (&s, T0 + 11, 4.0),
        ])
        .unwrap();
    assert_eq!((r.appended, r.out_of_order), (2, 2));
}

#[test]
fn a_crash_after_a_block_cut_replays_only_the_head() {
    let dir = TempDir::new().unwrap();
    let mut db = Tsdb::open(dir.path(), opts()).unwrap();
    fill(&mut db, T0, T0 + 4 * HOUR + 30 * MIN, 30_000);
    assert_eq!(db.stats().blocks, 1);
    db.flush().unwrap();
    let expected = db.select(&[], i64::MIN, i64::MAX).unwrap();
    // Unflushed, and short of the next cut (due at T0+5h): lost by the crash.
    fill(
        &mut db,
        T0 + 4 * HOUR + 30 * MIN,
        T0 + 4 * HOUR + 35 * MIN,
        30_000,
    );
    kill(db);
    let db = Tsdb::open(dir.path(), opts()).unwrap();
    assert_eq!(db.select(&[], i64::MIN, i64::MAX).unwrap(), expected);
}
