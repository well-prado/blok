//! The store: options, open and recovery, appends, scrape ingest and WAL flushing.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::block::{Block, TMP_PREFIX};
use crate::chunk::MAX_CHUNK_SAMPLES;
use crate::error::TsdbError;
use crate::exposition::parse_exposition;
use crate::head::{Appended, Head};
use crate::model::{APP_LABEL, IngestReport, Labels, TEAM_LABEL, is_stale, stale_nan};
use crate::wal::{Wal, WalRecord};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// Pending WAL bytes that force a flush before the interval ends.
const MAX_PENDING_WAL_BYTES: usize = 16 << 20;

/// How the store behaves. [`TsdbOptions::default`] is the ADR 0047 setting.
#[derive(Debug, Clone)]
pub struct TsdbOptions {
    /// How often appended samples are written and `fsync`ed to the WAL (default 10 s). A crash
    /// loses at most the samples appended since the last flush.
    pub flush_interval: Duration,
    /// Time range of a block cut from the head, aligned to multiples of it (default 2 h).
    pub block_range_ms: i64,
    /// Windows adjacent blocks are compacted into, smallest first (default 6 h, then 24 h).
    pub compaction_ranges_ms: Vec<i64>,
    /// Blocks whose range ended longer ago than this are deleted (default 90 days).
    pub retention_ms: i64,
    /// Raw blocks whose range ended longer ago than this are replaced by a downsampled copy
    /// (default 15 days); `None` keeps raw samples until retention.
    pub downsample_after_ms: Option<i64>,
    /// Resolution of downsampled blocks (default 5 minutes).
    pub downsample_resolution_ms: i64,
    /// Series a team may hold in the head (default 100 000).
    pub max_series_per_team: usize,
    /// Per-team overrides of [`Self::max_series_per_team`].
    pub team_series_limits: HashMap<String, usize>,
    /// Samples per chunk (default 120).
    pub chunk_samples: usize,
}

impl Default for TsdbOptions {
    fn default() -> Self {
        Self {
            flush_interval: Duration::from_secs(10),
            block_range_ms: 2 * HOUR_MS,
            compaction_ranges_ms: vec![6 * HOUR_MS, DAY_MS],
            retention_ms: 90 * DAY_MS,
            downsample_after_ms: Some(15 * DAY_MS),
            downsample_resolution_ms: 5 * 60_000,
            max_series_per_team: 100_000,
            team_series_limits: HashMap::new(),
            chunk_samples: MAX_CHUNK_SAMPLES,
        }
    }
}

impl TsdbOptions {
    /// The series cap of one team.
    pub fn series_limit(&self, team: &str) -> usize {
        self.team_series_limits
            .get(team)
            .copied()
            .unwrap_or(self.max_series_per_team)
    }
}

/// An embedded time-series store rooted at one directory (`wal` and `blocks/` inside).
///
/// Writes take `&mut self` and reads `&self`: wrap it in a lock to share it between threads.
#[derive(Debug)]
pub struct Tsdb {
    pub(crate) dir: PathBuf,
    pub(crate) opts: TsdbOptions,
    pub(crate) head: Head,
    pub(crate) wal: Wal,
    /// Persisted blocks, ordered by `mint`.
    pub(crate) blocks: Vec<Block>,
    /// Samples older than this belong to a block and are refused (end of the newest block).
    pub(crate) min_valid_t: i64,
    pub(crate) last_flush: Instant,
    /// Series each scrape target exported in its last scrape (for staleness markers).
    pub(crate) targets: HashMap<String, HashSet<u64>>,
    pub(crate) next_block_seq: u64,
}

impl Tsdb {
    /// Opens the store, finishing any interrupted block write or compaction and replaying the
    /// WAL into the head.
    pub fn open(dir: impl AsRef<Path>, opts: TsdbOptions) -> Result<Self, TsdbError> {
        let dir = dir.as_ref().to_owned();
        let blocks_dir = dir.join("blocks");
        fs::create_dir_all(&blocks_dir)?;
        let (blocks, next_block_seq) = load_blocks(&blocks_dir)?;
        let min_valid_t = blocks.iter().map(|b| b.meta.maxt).max().unwrap_or(i64::MIN);
        let (wal, records) = Wal::open(&dir.join("wal"))?;
        let mut db = Self {
            dir,
            opts,
            head: Head::default(),
            wal,
            blocks,
            min_valid_t,
            last_flush: Instant::now(),
            targets: HashMap::new(),
            next_block_seq,
        };
        db.replay(records);
        Ok(db)
    }

    fn replay(&mut self, records: Vec<WalRecord>) {
        for record in records {
            match record {
                WalRecord::Series { id, labels } => self.head.restore(id, labels),
                WalRecord::Samples(samples) => {
                    for (id, t, v) in samples {
                        self.head.append(id, t, v, self.min_valid_t);
                    }
                }
            }
        }
    }

    pub(crate) fn blocks_dir(&self) -> PathBuf {
        self.dir.join("blocks")
    }

    /// Appends one sample. The labels must carry non-empty `team` and `app`; a new series past
    /// its team's cap fails with `series_limit`. Returns whether the sample was stored (`false`
    /// when out of order or older than the newest block).
    pub fn append(&mut self, labels: &Labels, t: i64, v: f64) -> Result<bool, TsdbError> {
        check_tenant(labels)?;
        let stored = self.append_unchecked(labels, t, v)? == Appended::Stored;
        self.after_write()?;
        Ok(stored)
    }

    /// Appends many samples; a sample refused by the series cap is counted, not fatal.
    pub fn append_batch<'a>(
        &mut self,
        samples: impl IntoIterator<Item = (&'a Labels, i64, f64)>,
    ) -> Result<IngestReport, TsdbError> {
        let samples: Vec<_> = samples.into_iter().collect();
        for (labels, _, _) in &samples {
            check_tenant(labels)?;
        }
        let mut report = IngestReport::default();
        for (labels, t, v) in samples {
            report.add(count(&self.append_unchecked(labels, t, v)));
        }
        self.after_write()?;
        Ok(report)
    }

    pub(crate) fn append_unchecked(
        &mut self,
        labels: &Labels,
        t: i64,
        v: f64,
    ) -> Result<Appended, TsdbError> {
        let id = self.series_id(labels)?;
        Ok(self.append_id(id, t, v))
    }

    fn append_id(&mut self, id: u64, t: i64, v: f64) -> Appended {
        let result = self.head.append(id, t, v, self.min_valid_t);
        if result == Appended::Stored {
            self.wal.log_sample(id, t, v);
        }
        result
    }

    fn series_id(&mut self, labels: &Labels) -> Result<u64, TsdbError> {
        if let Some(id) = self.head.id_of(labels) {
            return Ok(id);
        }
        let team = labels.get(TEAM_LABEL).map_or("", String::as_str);
        let limit = self.opts.series_limit(team);
        if self.head.team_count(team) >= limit {
            return Err(TsdbError::SeriesLimit {
                team: team.to_owned(),
                limit,
            });
        }
        let id = self.head.create(labels.clone());
        self.wal.log_series(id, labels);
        Ok(id)
    }

    /// Parses one scrape of a target and stores it. `target_labels` (which must hold `team` and
    /// `app`, and usually `job` and `instance`) are added to every series and win over scraped
    /// labels of the same name, which are kept as `exported_<name>`, so an app can never write
    /// into another team's series. Samples without a timestamp get `ts_ms`. A series the target
    /// exported last time and not now gets a staleness marker at `ts_ms`. A line that does not
    /// parse fails the scrape and stores nothing.
    pub fn ingest_scrape(
        &mut self,
        text: &str,
        target_labels: &Labels,
        ts_ms: i64,
    ) -> Result<IngestReport, TsdbError> {
        check_tenant(target_labels)?;
        let parsed = parse_exposition(text)?;
        let mut report = IngestReport::default();
        let mut seen = HashSet::with_capacity(parsed.len());
        for (scraped, value, ts) in parsed {
            let labels = merge_target_labels(scraped, target_labels);
            match self.series_id(&labels) {
                Ok(id) => {
                    seen.insert(id);
                    report.add(count(&Ok(self.append_id(id, ts.unwrap_or(ts_ms), value))));
                }
                Err(err) => report.add(count(&Err(err))),
            }
        }
        report.stale_markers = self.mark_stale(target_key(target_labels), seen, ts_ms);
        self.after_write()?;
        Ok(report)
    }

    fn mark_stale(&mut self, key: String, seen: HashSet<u64>, ts_ms: i64) -> usize {
        let vanished: Vec<u64> = self
            .targets
            .get(&key)
            .map(|previous| previous.difference(&seen).copied().collect())
            .unwrap_or_default();
        self.targets.insert(key, seen);
        let mut marked = 0;
        for id in vanished {
            let already = self.head.last_sample(id).is_none_or(|(_, v)| is_stale(v));
            if !already && self.append_id(id, ts_ms, stale_nan()) == Appended::Stored {
                marked += 1;
            }
        }
        marked
    }

    pub(crate) fn after_write(&mut self) -> Result<(), TsdbError> {
        self.cut_ready_blocks()?;
        if self.last_flush.elapsed() >= self.opts.flush_interval
            || self.wal.pending_bytes() >= MAX_PENDING_WAL_BYTES
        {
            self.flush()?;
        }
        Ok(())
    }

    /// Writes and `fsync`s the WAL now. Call it from a timer when appends may pause for longer
    /// than the flush interval (appends only check the interval when they happen).
    pub fn flush(&mut self) -> Result<(), TsdbError> {
        self.wal.flush()?;
        self.last_flush = Instant::now();
        Ok(())
    }

    /// Flushes the WAL and closes the store (dropping it flushes too, best effort).
    pub fn close(mut self) -> Result<(), TsdbError> {
        self.flush()
    }
}

impl Drop for Tsdb {
    fn drop(&mut self) {
        let _ = self.wal.flush();
    }
}

fn check_tenant(labels: &Labels) -> Result<(), TsdbError> {
    for name in [TEAM_LABEL, APP_LABEL] {
        if labels.get(name).is_none_or(String::is_empty) {
            return Err(TsdbError::MissingTenant(name));
        }
    }
    Ok(())
}

fn count(result: &Result<Appended, TsdbError>) -> IngestReport {
    let mut r = IngestReport::default();
    match result {
        Ok(Appended::Stored) => r.appended = 1,
        Ok(Appended::OutOfOrder) => r.out_of_order = 1,
        Ok(Appended::OutOfBounds) => r.out_of_bounds = 1,
        Err(_) => r.series_limited = 1,
    }
    r
}

fn merge_target_labels(mut scraped: Labels, target: &Labels) -> Labels {
    for (name, value) in target {
        if let Some(old) = scraped.remove(name) {
            scraped.insert(format!("exported_{name}"), old);
        }
        scraped.insert(name.clone(), value.clone());
    }
    scraped
}

fn target_key(target: &Labels) -> String {
    let mut key = String::new();
    for (k, v) in target {
        key.push_str(k);
        key.push('\u{1}');
        key.push_str(v);
        key.push('\u{2}');
    }
    key
}

/// Opens every block, removing half-written ones and blocks a finished compaction replaced.
fn load_blocks(blocks_dir: &Path) -> Result<(Vec<Block>, u64), TsdbError> {
    let mut blocks = Vec::new();
    let mut next_seq = 1u64;
    for entry in fs::read_dir(blocks_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(TMP_PREFIX) {
            fs::remove_dir_all(entry.path())?;
            continue;
        }
        if let Some(seq) = name.strip_prefix('b').and_then(|s| s.parse::<u64>().ok()) {
            next_seq = next_seq.max(seq + 1);
        }
        blocks.push(Block::open(&entry.path())?);
    }
    let replaced: HashSet<String> = blocks
        .iter()
        .flat_map(|b| b.meta.sources.iter().cloned())
        .collect();
    let mut kept = Vec::with_capacity(blocks.len());
    for block in blocks {
        if replaced.contains(&block.name) {
            block.delete()?;
        } else {
            kept.push(block);
        }
    }
    kept.sort_by_key(|b| (b.meta.mint, b.meta.resolution_ms));
    Ok((kept, next_seq))
}
