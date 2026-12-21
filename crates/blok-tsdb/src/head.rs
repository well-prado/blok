//! The in-memory head: the newest samples of every active series, before they are cut into a
//! block. Each series keeps its samples in a plain sorted vector (≈ 16 bytes a sample); the head
//! holds at most about 1.5 block ranges of data.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::{Labels, Matcher, Sample, TEAM_LABEL, matches_all};
use crate::wal::WalRecord;

#[derive(Debug)]
pub(crate) struct MemSeries {
    pub(crate) labels: Labels,
    pub(crate) samples: Vec<Sample>,
}

/// What an append did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Appended {
    Stored,
    OutOfOrder,
    OutOfBounds,
}

#[derive(Debug, Default)]
pub(crate) struct Head {
    series: HashMap<u64, MemSeries>,
    by_labels: HashMap<Labels, u64>,
    team_series: HashMap<String, usize>,
    next_id: u64,
    /// Oldest and newest timestamps in the head, kept up to date on append and drain.
    range: Option<(i64, i64)>,
}

impl Head {
    pub(crate) fn id_of(&self, labels: &Labels) -> Option<u64> {
        self.by_labels.get(labels).copied()
    }

    pub(crate) fn team_count(&self, team: &str) -> usize {
        self.team_series.get(team).copied().unwrap_or(0)
    }

    /// Creates a series (the caller checked the cap) and returns its id.
    pub(crate) fn create(&mut self, labels: Labels) -> u64 {
        let id = self.next_id;
        self.insert(id, labels);
        id
    }

    /// Re-creates a series read from the WAL under its old id.
    pub(crate) fn restore(&mut self, id: u64, labels: Labels) {
        if !self.series.contains_key(&id) && !self.by_labels.contains_key(&labels) {
            self.insert(id, labels);
        }
    }

    fn insert(&mut self, id: u64, labels: Labels) {
        let team = labels.get(TEAM_LABEL).cloned().unwrap_or_default();
        *self.team_series.entry(team).or_default() += 1;
        self.by_labels.insert(labels.clone(), id);
        self.series.insert(
            id,
            MemSeries {
                labels,
                samples: Vec::new(),
            },
        );
        self.next_id = self.next_id.max(id + 1);
    }

    pub(crate) fn append(&mut self, id: u64, t: i64, v: f64, min_valid: i64) -> Appended {
        let Some(s) = self.series.get_mut(&id) else {
            return Appended::OutOfBounds;
        };
        if t < min_valid {
            return Appended::OutOfBounds;
        }
        if s.samples.last().is_some_and(|&(last, _)| t <= last) {
            return Appended::OutOfOrder;
        }
        s.samples.push((t, v));
        self.range = Some(self.range.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))));
        Appended::Stored
    }

    pub(crate) fn last_sample(&self, id: u64) -> Option<Sample> {
        self.series.get(&id)?.samples.last().copied()
    }

    /// Oldest and newest timestamps in the head.
    pub(crate) fn time_range(&self) -> Option<(i64, i64)> {
        self.range
    }

    fn scan_range(&self) -> Option<(i64, i64)> {
        let mut range: Option<(i64, i64)> = None;
        for s in self.series.values() {
            if let (Some(first), Some(last)) = (s.samples.first(), s.samples.last()) {
                range = Some(match range {
                    None => (first.0, last.0),
                    Some((lo, hi)) => (lo.min(first.0), hi.max(last.0)),
                });
            }
        }
        range
    }

    /// Removes and returns every sample older than `end`, by series.
    pub(crate) fn drain_before(&mut self, end: i64) -> BTreeMap<Labels, Vec<Sample>> {
        let mut out = BTreeMap::new();
        for s in self.series.values_mut() {
            let split = s.samples.partition_point(|&(t, _)| t < end);
            if split > 0 {
                let rest = s.samples.split_off(split);
                let old = std::mem::replace(&mut s.samples, rest);
                out.insert(s.labels.clone(), old);
            }
        }
        self.range = self.scan_range();
        out
    }

    /// Drops series with no samples left that no scrape target still exports.
    pub(crate) fn gc(&mut self, keep: &HashSet<u64>) {
        let doomed: Vec<u64> = self
            .series
            .iter()
            .filter(|(id, s)| s.samples.is_empty() && !keep.contains(id))
            .map(|(id, _)| *id)
            .collect();
        for id in doomed {
            if let Some(s) = self.series.remove(&id) {
                self.by_labels.remove(&s.labels);
                let team = s.labels.get(TEAM_LABEL).map_or("", String::as_str);
                if let Some(n) = self.team_series.get_mut(team) {
                    *n = n.saturating_sub(1);
                }
            }
        }
    }

    /// The head as WAL records (for the log rewrite after a cut).
    pub(crate) fn records(&self) -> Vec<WalRecord> {
        let mut ids: Vec<&u64> = self.series.keys().collect();
        ids.sort_unstable();
        let mut out = Vec::with_capacity(ids.len() + 1);
        let mut samples = Vec::new();
        for id in ids {
            if let Some(s) = self.series.get(id) {
                out.push(WalRecord::Series {
                    id: *id,
                    labels: s.labels.clone(),
                });
                samples.extend(s.samples.iter().map(|&(t, v)| (*id, t, v)));
            }
        }
        if !samples.is_empty() {
            out.push(WalRecord::Samples(samples));
        }
        out
    }

    pub(crate) fn matching<'a>(
        &'a self,
        matchers: &'a [Matcher],
    ) -> impl Iterator<Item = &'a MemSeries> + 'a {
        self.series
            .values()
            .filter(move |s| matches_all(matchers, &s.labels))
    }

    pub(crate) fn num_series(&self) -> usize {
        self.series.len()
    }

    pub(crate) fn num_samples(&self) -> usize {
        self.series.values().map(|s| s.samples.len()).sum()
    }
}
