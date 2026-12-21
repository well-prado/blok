//! Cutting the head into blocks, compaction, downsampling and retention.

use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use crate::block::{Block, NewBlock, write_block};
use crate::db::Tsdb;
use crate::error::TsdbError;
use crate::model::{Labels, Sample};

/// What one [`Tsdb::maintain`] pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub blocks_cut: usize,
    pub compactions: usize,
    pub downsampled: usize,
    pub deleted: usize,
}

fn align_down(t: i64, range: i64) -> i64 {
    t.div_euclid(range).saturating_mul(range)
}

impl Tsdb {
    /// Cuts every aligned block range the head has fully passed (the head keeps half a range of
    /// newer data, as Prometheus). Appends call this; it is cheap when nothing is due.
    pub fn cut_ready_blocks(&mut self) -> Result<usize, TsdbError> {
        let range = self.opts.block_range_ms.max(1);
        let mut cut = 0;
        while let Some((mint, maxt)) = self.head.time_range() {
            let start = align_down(mint, range);
            let end = start.saturating_add(range);
            if maxt < end.saturating_add(range / 2) {
                break;
            }
            self.cut_block(start, end)?;
            cut += 1;
        }
        Ok(cut)
    }

    /// Cuts the whole head into blocks now (every aligned range up to its newest sample). Later
    /// samples older than the end of that range are refused, so use it at shutdown or in tests.
    pub fn persist_head(&mut self) -> Result<usize, TsdbError> {
        let range = self.opts.block_range_ms.max(1);
        let mut cut = 0;
        while let Some((mint, _)) = self.head.time_range() {
            let start = align_down(mint, range);
            self.cut_block(start, start.saturating_add(range))?;
            cut += 1;
        }
        Ok(cut)
    }

    fn cut_block(&mut self, start: i64, end: i64) -> Result<(), TsdbError> {
        let data = self.head.drain_before(end);
        if !data.is_empty() {
            let block = self.write(
                NewBlock {
                    mint: start,
                    maxt: end,
                    resolution_ms: 0,
                    level: 1,
                    sources: &[],
                    chunk_samples: self.opts.chunk_samples,
                },
                &data,
            )?;
            self.insert_block(block);
        }
        self.min_valid_t = self.min_valid_t.max(end);
        let active: HashSet<u64> = self.targets.values().flatten().copied().collect();
        self.head.gc(&active);
        // The block holds what left the head: the log keeps only what the head still has.
        self.wal.rewrite(&self.head.records())?;
        self.last_flush = Instant::now();
        Ok(())
    }

    fn write(
        &mut self,
        spec: NewBlock<'_>,
        data: &BTreeMap<Labels, Vec<Sample>>,
    ) -> Result<Block, TsdbError> {
        let name = format!("b{:010}", self.next_block_seq);
        self.next_block_seq += 1;
        write_block(&self.blocks_dir(), &name, spec, data)
    }

    fn insert_block(&mut self, block: Block) {
        let key = (block.meta.mint, block.meta.resolution_ms);
        let at = self
            .blocks
            .partition_point(|b| (b.meta.mint, b.meta.resolution_ms) <= key);
        self.blocks.insert(at, block);
    }

    /// Replaces `sources` by `block`: the new block is on disk (and names its sources) before
    /// any source is deleted, so a crash in between keeps the data once.
    fn replace_blocks(&mut self, sources: &[String], block: Block) -> Result<(), TsdbError> {
        let mut kept = Vec::with_capacity(self.blocks.len());
        for b in std::mem::take(&mut self.blocks) {
            if sources.contains(&b.name) {
                b.delete()?;
            } else {
                kept.push(b);
            }
        }
        self.blocks = kept;
        self.insert_block(block);
        Ok(())
    }

    /// Merges adjacent blocks of the same resolution that fall in one closed window of each
    /// compaction range (smallest range first). Returns how many merges happened.
    pub fn compact(&mut self) -> Result<usize, TsdbError> {
        let mut merges = 0;
        for range in self.opts.compaction_ranges_ms.clone() {
            while let Some((window, group)) = self.plan_compaction(range.max(1)) {
                self.merge(window, range, &group)?;
                merges += 1;
            }
        }
        Ok(merges)
    }

    fn plan_compaction(&self, range: i64) -> Option<(i64, Vec<String>)> {
        let mut groups: BTreeMap<(i64, i64), Vec<String>> = BTreeMap::new();
        for b in &self.blocks {
            let window = align_down(b.meta.mint, range);
            let window_end = window.saturating_add(range);
            let fits = b.meta.maxt <= window_end && b.meta.maxt - b.meta.mint < range;
            if fits && window_end <= self.min_valid_t {
                groups
                    .entry((b.meta.resolution_ms, window))
                    .or_default()
                    .push(b.name.clone());
            }
        }
        groups
            .into_iter()
            .find(|(_, names)| names.len() >= 2)
            .map(|((_, window), names)| (window, names))
    }

    fn merge(&mut self, window: i64, range: i64, names: &[String]) -> Result<(), TsdbError> {
        let mut data: BTreeMap<Labels, Vec<Sample>> = BTreeMap::new();
        let mut level = 0;
        let mut resolution_ms = 0;
        for b in self.blocks.iter().filter(|b| names.contains(&b.name)) {
            for (labels, samples) in b.read_all()? {
                data.entry(labels).or_default().extend(samples);
            }
            level = level.max(b.meta.level);
            resolution_ms = b.meta.resolution_ms;
        }
        for samples in data.values_mut() {
            sort_dedup(samples);
        }
        let spec = NewBlock {
            mint: window,
            maxt: window.saturating_add(range),
            resolution_ms,
            level: level + 1,
            sources: names,
            chunk_samples: self.opts.chunk_samples,
        };
        let block = self.write(spec, &data)?;
        self.replace_blocks(names, block)
    }

    /// Replaces raw blocks whose range ended before `now_ms - downsample_after` by a copy at
    /// the downsampling resolution (see [`downsample_samples`]). Returns how many it replaced.
    pub fn downsample(&mut self, now_ms: i64) -> Result<usize, TsdbError> {
        let Some(after) = self.opts.downsample_after_ms else {
            return Ok(0);
        };
        let res = self.opts.downsample_resolution_ms.max(1);
        let due: Vec<String> = self
            .blocks
            .iter()
            .filter(|b| b.meta.resolution_ms == 0 && b.meta.maxt <= now_ms.saturating_sub(after))
            .map(|b| b.name.clone())
            .collect();
        for name in &due {
            let Some(src) = self.blocks.iter().find(|b| &b.name == name) else {
                continue;
            };
            let data: BTreeMap<Labels, Vec<Sample>> = src
                .read_all()?
                .into_iter()
                .map(|(labels, samples)| (labels, downsample_samples(&samples, res)))
                .collect();
            let spec = NewBlock {
                mint: src.meta.mint,
                maxt: src.meta.maxt,
                resolution_ms: res,
                level: src.meta.level,
                sources: std::slice::from_ref(name),
                chunk_samples: self.opts.chunk_samples,
            };
            let block = self.write(spec, &data)?;
            self.replace_blocks(std::slice::from_ref(name), block)?;
        }
        Ok(due.len())
    }

    /// Deletes whole blocks whose range ended before `now_ms - retention`.
    pub fn apply_retention(&mut self, now_ms: i64) -> Result<usize, TsdbError> {
        let cutoff = now_ms.saturating_sub(self.opts.retention_ms);
        let mut deleted = 0;
        let mut kept = Vec::with_capacity(self.blocks.len());
        for b in std::mem::take(&mut self.blocks) {
            if b.meta.maxt <= cutoff {
                b.delete()?;
                deleted += 1;
            } else {
                kept.push(b);
            }
        }
        self.blocks = kept;
        Ok(deleted)
    }

    /// One maintenance pass: cut due blocks, retention, downsampling, then compaction. Run it
    /// every few minutes with the wall clock.
    pub fn maintain(&mut self, now_ms: i64) -> Result<MaintenanceReport, TsdbError> {
        let blocks_cut = self.cut_ready_blocks()?;
        let deleted = self.apply_retention(now_ms)?;
        let downsampled = self.downsample(now_ms)?;
        let compactions = self.compact()?;
        Ok(MaintenanceReport {
            blocks_cut,
            compactions,
            downsampled,
            deleted,
        })
    }
}

fn sort_dedup(samples: &mut Vec<Sample>) {
    samples.sort_by_key(|&(t, _)| t);
    samples.dedup_by_key(|&mut (t, _)| t);
}

/// Downsampling keeps, for every series and every `resolution_ms` bucket
/// (`[k·res, (k+1)·res)`), the **last** sample of the bucket with its original timestamp and
/// value, a staleness marker included. Counters (and a histogram's `_bucket`/`_sum`/`_count`)
/// keep their exact value at that time, so `increase` and `rate` over windows of at least two
/// buckets stay right; a gauge keeps its last value per bucket (min, max and mean within a bucket
/// are not kept).
pub fn downsample_samples(samples: &[Sample], resolution_ms: i64) -> Vec<Sample> {
    let res = resolution_ms.max(1);
    let mut out: Vec<Sample> = Vec::new();
    for &(t, v) in samples {
        let bucket = t.div_euclid(res);
        match out.last_mut() {
            Some(last) if last.0.div_euclid(res) == bucket => *last = (t, v),
            _ => out.push((t, v)),
        }
    }
    out
}
