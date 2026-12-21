//! Reads: series selection by matchers and time range, label names and values, stats, and a
//! team-scoped view.

use std::collections::{BTreeMap, BTreeSet};

use crate::db::Tsdb;
use crate::error::TsdbError;
use crate::model::{Labels, Matcher, Sample, Series, Stats, TEAM_LABEL, matches_all};

impl Tsdb {
    /// Every series matching all `matchers` with its samples in `[start_ms, end_ms]` (both
    /// inclusive), from blocks and the head, ordered by labels; samples oldest first, one per
    /// timestamp. Staleness markers are returned as stored (see [`crate::is_stale`]).
    pub fn select(
        &self,
        matchers: &[Matcher],
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Series>, TsdbError> {
        let mut found: BTreeMap<Labels, Vec<Sample>> = BTreeMap::new();
        for block in self.overlapping(start_ms, end_ms) {
            let mut file = None;
            for s in &block.series {
                let hit = s
                    .chunks
                    .iter()
                    .any(|c| c.maxt >= start_ms && c.mint <= end_ms);
                if !hit || !matches_all(matchers, &s.labels) {
                    continue;
                }
                let f = match &mut file {
                    Some(f) => f,
                    None => file.insert(block.chunks_file()?),
                };
                let samples = block.read_series(f, s, start_ms, end_ms)?;
                found.entry(s.labels.clone()).or_default().extend(samples);
            }
        }
        for s in self.head.matching(matchers) {
            let from = s.samples.partition_point(|&(t, _)| t < start_ms);
            let to = s.samples.partition_point(|&(t, _)| t <= end_ms);
            if from < to {
                found
                    .entry(s.labels.clone())
                    .or_default()
                    .extend_from_slice(&s.samples[from..to]);
            }
        }
        Ok(found
            .into_iter()
            .filter(|(_, samples)| !samples.is_empty())
            .map(|(labels, mut samples)| {
                samples.sort_by_key(|&(t, _)| t);
                samples.dedup_by_key(|&mut (t, _)| t);
                Series { labels, samples }
            })
            .collect())
    }

    fn overlapping(&self, start: i64, end: i64) -> impl Iterator<Item = &crate::block::Block> {
        self.blocks
            .iter()
            .filter(move |b| b.meta.mint <= end && b.meta.maxt > start)
    }

    /// Label sets of the series matching `matchers` with samples in `[start_ms, end_ms]`,
    /// without reading any sample from disk.
    pub fn series(&self, matchers: &[Matcher], start_ms: i64, end_ms: i64) -> Vec<Labels> {
        let mut out = BTreeSet::new();
        for block in self.overlapping(start_ms, end_ms) {
            for s in &block.series {
                let hit = s
                    .chunks
                    .iter()
                    .any(|c| c.maxt >= start_ms && c.mint <= end_ms);
                if hit && matches_all(matchers, &s.labels) {
                    out.insert(s.labels.clone());
                }
            }
        }
        for s in self.head.matching(matchers) {
            if s.samples.iter().any(|&(t, _)| t >= start_ms && t <= end_ms) {
                out.insert(s.labels.clone());
            }
        }
        out.into_iter().collect()
    }

    fn all_label_sets<'a>(&'a self, matchers: &'a [Matcher]) -> impl Iterator<Item = &'a Labels> {
        self.blocks
            .iter()
            .flat_map(|b| b.series.iter().map(|s| &s.labels))
            .chain(self.head.matching(&[]).map(|s| &s.labels))
            .filter(move |l| matches_all(matchers, l))
    }

    /// Sorted label names of every stored series matching `matchers` (all with none).
    pub fn label_names(&self, matchers: &[Matcher]) -> Vec<String> {
        let names: BTreeSet<&String> = self
            .all_label_sets(matchers)
            .flat_map(|l| l.keys())
            .collect();
        names.into_iter().cloned().collect()
    }

    /// Sorted values of label `name` over every stored series matching `matchers`.
    pub fn label_values(&self, name: &str, matchers: &[Matcher]) -> Vec<String> {
        let values: BTreeSet<&String> = self
            .all_label_sets(matchers)
            .filter_map(|l| l.get(name))
            .collect();
        values.into_iter().cloned().collect()
    }

    /// Counters of the head, the blocks and the WAL.
    pub fn stats(&self) -> Stats {
        let block_series: BTreeSet<&Labels> = self
            .blocks
            .iter()
            .flat_map(|b| b.series.iter().map(|s| &s.labels))
            .collect();
        Stats {
            head_series: self.head.num_series(),
            head_samples: self.head.num_samples(),
            blocks: self.blocks.len(),
            block_series: block_series.len(),
            block_samples: self.blocks.iter().map(|b| b.meta.num_samples).sum(),
            block_bytes: self.blocks.iter().map(|b| b.bytes).sum(),
            wal_bytes: self.wal.size_on_disk(),
        }
    }

    /// Bytes per sample on disk over the persisted blocks.
    pub fn bytes_per_sample(&self) -> f64 {
        self.stats().bytes_per_sample()
    }

    /// Metadata of the persisted blocks, oldest first.
    pub fn blocks(&self) -> Vec<crate::block::BlockMeta> {
        self.blocks.iter().map(|b| b.meta.clone()).collect()
    }

    /// A read view that only ever sees one team's series: every call adds `team="<team>"` to
    /// its matchers, so a query cannot drop the tenant.
    pub fn team<'a>(&'a self, team: &str) -> TeamView<'a> {
        TeamView {
            db: self,
            team: Matcher::eq(TEAM_LABEL, team),
        }
    }
}

/// See [`Tsdb::team`].
#[derive(Debug)]
pub struct TeamView<'a> {
    db: &'a Tsdb,
    team: Matcher,
}

impl TeamView<'_> {
    fn scoped(&self, matchers: &[Matcher]) -> Vec<Matcher> {
        let mut all = Vec::with_capacity(matchers.len() + 1);
        all.push(self.team.clone());
        all.extend_from_slice(matchers);
        all
    }

    pub fn select(&self, m: &[Matcher], start: i64, end: i64) -> Result<Vec<Series>, TsdbError> {
        self.db.select(&self.scoped(m), start, end)
    }

    pub fn series(&self, m: &[Matcher], start: i64, end: i64) -> Vec<Labels> {
        self.db.series(&self.scoped(m), start, end)
    }

    pub fn label_names(&self, m: &[Matcher]) -> Vec<String> {
        self.db.label_names(&self.scoped(m))
    }

    pub fn label_values(&self, name: &str, m: &[Matcher]) -> Vec<String> {
        self.db.label_values(name, &self.scoped(m))
    }
}
