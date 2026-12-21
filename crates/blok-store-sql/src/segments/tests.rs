use std::path::PathBuf;

use blok_engine::streams::StreamRecord;
use blok_engine::streams_tier::SegmentTier;
use serde_json::json;

use super::{FsyncPolicy, SegmentConfig, SegmentStore};

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir(name: &str) -> Dir {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Dir(std::env::temp_dir().join(format!("blok-seg-{name}-{nanos}")))
}

fn small() -> SegmentConfig {
    SegmentConfig {
        max_segment_bytes: 1_024,
        fsync: FsyncPolicy::Always,
        index_every: 128,
    }
}

fn rec(offset: u64, at: u64) -> StreamRecord {
    StreamRecord {
        stream: "orders.v1".into(),
        partition: 2,
        offset,
        id: format!("id-{offset}"),
        key: offset.is_multiple_of(2).then(|| format!("k{offset}")),
        value: json!({ "n": offset, "pad": "x".repeat(20) }),
        appended_at_ms: at,
    }
}

fn offsets(found: &[StreamRecord]) -> Vec<u64> {
    found.iter().map(|r| r.offset).collect()
}

fn logs(store: &SegmentStore) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(store.partition_dir("orders.v1", 2))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    found.sort();
    found
}

#[test]
fn writes_reads_and_rolls_segments() {
    let d = dir("roll");
    let store = SegmentStore::open(&d.0, small()).unwrap();
    let batch: Vec<_> = (0..100).map(|o| rec(o, 1_000 + o)).collect();
    assert_eq!(store.append(&batch[..60]).unwrap(), 60);
    assert_eq!(
        store.append(&batch[50..]).unwrap(),
        40,
        "offsets held are skipped"
    );
    assert_eq!(store.next_offset("orders.v1", 2).unwrap(), 100);
    let stats = store.stats("orders.v1", 2).unwrap();
    assert!(stats.segments > 3, "1 KiB segments roll: {stats:?}");
    assert_eq!(stats.first_offset, Some(0));
    for log in logs(&store) {
        assert!(std::fs::metadata(log).unwrap().len() <= 1_024);
    }
    let all = store.read("orders.v1", 2, 0, 1_000).unwrap();
    assert_eq!(offsets(&all), (0..100).collect::<Vec<_>>());
    assert_eq!(all[7], batch[7], "a record reads back as written");
    assert_eq!(all[7].key, None);
    let mid = store.read("orders.v1", 2, 37, 5).unwrap();
    assert_eq!(offsets(&mid), vec![37, 38, 39, 40, 41]);
    assert_eq!(store.read("orders.v1", 2, 100, 5).unwrap(), Vec::new());
    assert_eq!(
        store.offset_at_time("orders.v1", 2, 1_050).unwrap(),
        Some(50)
    );
    assert_eq!(
        store.next_offset("orders.v1", 0).unwrap(),
        0,
        "another partition"
    );
    drop(store);
    // Reopened (and with every index lost) it knows the same.
    for idx in std::fs::read_dir(d.0.join("orders%2Ev1/2")).unwrap() {
        let p = idx.unwrap().path();
        if p.extension().is_some_and(|e| e == "index") {
            std::fs::remove_file(p).unwrap();
        }
    }
    let store = SegmentStore::open(&d.0, small()).unwrap();
    assert_eq!(store.next_offset("orders.v1", 2).unwrap(), 100);
    assert_eq!(
        offsets(&store.read("orders.v1", 2, 63, 3).unwrap()),
        vec![63, 64, 65]
    );
}

#[test]
fn reads_across_gaps_in_offsets() {
    let d = dir("gaps");
    let store = SegmentStore::open(&d.0, small()).unwrap();
    let batch: Vec<_> = [0, 1, 5, 6, 9].iter().map(|&o| rec(o, o)).collect();
    store.append(&batch).unwrap();
    assert_eq!(
        offsets(&store.read("orders.v1", 2, 2, 10).unwrap()),
        vec![5, 6, 9]
    );
    assert_eq!(store.next_offset("orders.v1", 2).unwrap(), 10);
}

#[test]
fn a_torn_write_is_cut_at_the_last_valid_record() {
    let d = dir("torn");
    let store = SegmentStore::open(&d.0, SegmentConfig::default()).unwrap();
    let batch: Vec<_> = (0..20).map(|o| rec(o, o)).collect();
    store.append(&batch).unwrap();
    let log = logs(&store).pop().unwrap();
    drop(store);
    // A crash in the middle of the last record's write.
    let len = std::fs::metadata(&log).unwrap().len();
    let file = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
    file.set_len(len - 7).unwrap();
    drop(file);
    let store = SegmentStore::open(&d.0, SegmentConfig::default()).unwrap();
    assert_eq!(
        store.next_offset("orders.v1", 2).unwrap(),
        19,
        "record 19 was torn"
    );
    assert!(
        std::fs::metadata(&log).unwrap().len() < len - 7,
        "the log was cut"
    );
    // The move appends it again from the database copy.
    assert_eq!(store.append(&batch[19..]).unwrap(), 1);
    let all = store.read("orders.v1", 2, 0, 100).unwrap();
    assert_eq!(offsets(&all), (0..20).collect::<Vec<_>>());
}

#[test]
fn a_corrupt_record_cuts_the_log_before_it() {
    let d = dir("crc");
    let store = SegmentStore::open(&d.0, SegmentConfig::default()).unwrap();
    store
        .append(&(0..10).map(|o| rec(o, o)).collect::<Vec<_>>())
        .unwrap();
    let log = logs(&store).pop().unwrap();
    drop(store);
    let mut raw = std::fs::read(&log).unwrap();
    let mut at = 0;
    for _ in 0..6 {
        let len = u32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
        at += 8 + len;
    }
    raw[at + 30] ^= 0xff; // a byte inside record 6's payload
    std::fs::write(&log, &raw).unwrap();
    let reader = SegmentStore::open_read_only(&d.0);
    assert_eq!(reader.next_offset("orders.v1", 2).unwrap(), 6);
    assert_eq!(
        std::fs::metadata(&log).unwrap().len(),
        raw.len() as u64,
        "read-only cuts nothing"
    );
    let store = SegmentStore::open(&d.0, SegmentConfig::default()).unwrap();
    assert_eq!(store.next_offset("orders.v1", 2).unwrap(), 6);
    assert_eq!(
        offsets(&store.read("orders.v1", 2, 0, 100).unwrap()),
        (0..6).collect::<Vec<_>>()
    );
}

#[test]
fn retention_deletes_whole_segments() {
    let d = dir("retain");
    let store = SegmentStore::open(&d.0, small()).unwrap();
    store
        .append(&(0..100).map(|o| rec(o, 1_000 + o)).collect::<Vec<_>>())
        .unwrap();
    let before = store.stats("orders.v1", 2).unwrap();
    // Nothing is old enough yet.
    let none = store.retain("orders.v1", 2, Some(1_000), None).unwrap();
    assert_eq!(none.segments, 0);
    let aged = store.retain("orders.v1", 2, Some(1_030), None).unwrap();
    assert!(aged.segments >= 1);
    let first = store.stats("orders.v1", 2).unwrap().first_offset.unwrap();
    assert!(
        first > 0 && first <= 30,
        "only segments wholly older go: {first}"
    );
    let read = store.read("orders.v1", 2, 0, 1).unwrap();
    assert_eq!(
        read[0].offset, first,
        "a group before the oldest kept reads from it"
    );
    let sized = store.retain("orders.v1", 2, None, Some(2_000)).unwrap();
    let after = store.stats("orders.v1", 2).unwrap();
    assert!(after.bytes <= 2_000 && sized.segments > 0);
    assert_eq!(
        after.next_offset, 100,
        "the newest segment stays while it fits"
    );
    assert_eq!(
        logs(&store).len() as u64,
        after.segments,
        "files went with them"
    );
    assert!(before.segments > after.segments);
    let all = store.retain("orders.v1", 2, Some(u64::MAX), None).unwrap();
    assert_eq!(all.segments, after.segments);
    assert_eq!(store.next_offset("orders.v1", 2).unwrap(), 0);
}

#[test]
fn one_process_writes_a_directory() {
    let d = dir("lock");
    let store = SegmentStore::open(&d.0, small()).unwrap();
    assert!(SegmentStore::open(&d.0, small()).is_err());
    let reader = SegmentStore::open_read_only(&d.0);
    assert!(reader.append(&[rec(0, 0)]).is_err());
    drop(store);
    assert!(SegmentStore::open(&d.0, small()).is_ok());
}

#[test]
fn fsync_policies_parse() {
    assert_eq!(FsyncPolicy::parse("always").unwrap(), FsyncPolicy::Always);
    assert_eq!(FsyncPolicy::parse("never").unwrap(), FsyncPolicy::Never);
    assert_eq!(
        FsyncPolicy::parse("200ms").unwrap(),
        FsyncPolicy::IntervalMs(200)
    );
    assert!(FsyncPolicy::parse("sometimes").is_err());
}
