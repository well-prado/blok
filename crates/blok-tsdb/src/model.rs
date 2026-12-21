//! Plain data types shared by the store and its readers (the `PromQL` engine, the HTTP API).
//!
//! They hold no reference into the store, so an adapter can convert them freely.

use std::collections::BTreeMap;

use regex::Regex;

use crate::error::TsdbError;

/// A series' label set, `__name__` included, ordered by label name.
pub type Labels = BTreeMap<String, String>;

/// One sample: unix time in milliseconds and its value.
pub type Sample = (i64, f64);

/// The label that holds a series' metric name.
pub const METRIC_NAME: &str = "__name__";
/// The tenancy label every series carries: the team that owns it.
pub const TEAM_LABEL: &str = "team";
/// The tenancy label every series carries: the app that exported it.
pub const APP_LABEL: &str = "app";

/// The bit pattern Prometheus writes as a staleness marker (a series vanished from its target).
pub const STALE_NAN_BITS: u64 = 0x7ff0_0000_0000_0002;

/// The staleness marker as a float. Compare with [`is_stale`], never with `==`.
pub fn stale_nan() -> f64 {
    f64::from_bits(STALE_NAN_BITS)
}

/// Whether a value is the staleness marker (and not any other `NaN`).
pub fn is_stale(value: f64) -> bool {
    value.to_bits() == STALE_NAN_BITS
}

/// One series and its samples in a queried range, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub labels: Labels,
    pub samples: Vec<Sample>,
}

/// How a [`Matcher`] compares a label value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOp {
    /// `=`
    Eq,
    /// `!=`
    Neq,
    /// `=~`, anchored at both ends like Prometheus.
    Re,
    /// `!~`, anchored at both ends like Prometheus.
    Nre,
}

/// A label matcher. A label a series does not carry reads as the empty string, as in Prometheus.
#[derive(Debug, Clone)]
pub struct Matcher {
    pub name: String,
    pub op: MatchOp,
    pub value: String,
    regex: Option<Regex>,
}

impl Matcher {
    /// A matcher; a regex one compiles `^(?:value)$` and fails with `invalid_matcher`.
    pub fn new(op: MatchOp, name: &str, value: &str) -> Result<Self, TsdbError> {
        let regex = match op {
            MatchOp::Eq | MatchOp::Neq => None,
            MatchOp::Re | MatchOp::Nre => {
                Some(Regex::new(&format!("^(?:{value})$")).map_err(|err| {
                    TsdbError::InvalidMatcher {
                        name: name.to_owned(),
                        reason: err.to_string(),
                    }
                })?)
            }
        };
        Ok(Self {
            name: name.to_owned(),
            op,
            value: value.to_owned(),
            regex,
        })
    }

    /// `name="value"`.
    pub fn eq(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            op: MatchOp::Eq,
            value: value.to_owned(),
            regex: None,
        }
    }

    /// Whether a label value (empty when the series lacks the label) passes.
    pub fn matches_value(&self, value: &str) -> bool {
        match (self.op, &self.regex) {
            (MatchOp::Eq, _) => value == self.value,
            (MatchOp::Neq, _) => value != self.value,
            (MatchOp::Re, Some(re)) => re.is_match(value),
            (MatchOp::Nre, Some(re)) => !re.is_match(value),
            (MatchOp::Re | MatchOp::Nre, None) => false,
        }
    }

    /// Whether a series' labels pass this matcher.
    pub fn matches(&self, labels: &Labels) -> bool {
        self.matches_value(labels.get(&self.name).map_or("", String::as_str))
    }
}

/// Whether a series' labels pass every matcher (an empty list passes everything).
pub fn matches_all(matchers: &[Matcher], labels: &Labels) -> bool {
    matchers.iter().all(|m| m.matches(labels))
}

/// What one [`crate::Tsdb::ingest_scrape`] or batch append did with its samples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestReport {
    /// Samples stored.
    pub appended: usize,
    /// Staleness markers written for series the target stopped exporting.
    pub stale_markers: usize,
    /// Samples older than or equal to their series' newest one (dropped, as Prometheus does).
    pub out_of_order: usize,
    /// Samples older than the newest block (dropped: blocks are immutable).
    pub out_of_bounds: usize,
    /// Samples of new series refused because their team reached its series cap (`series_limit`).
    pub series_limited: usize,
}

impl IngestReport {
    pub(crate) fn add(&mut self, other: Self) {
        self.appended += other.appended;
        self.stale_markers += other.stale_markers;
        self.out_of_order += other.out_of_order;
        self.out_of_bounds += other.out_of_bounds;
        self.series_limited += other.series_limited;
    }
}

/// Counters of the store's state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    /// Series in the in-memory head.
    pub head_series: usize,
    /// Samples in the in-memory head.
    pub head_samples: usize,
    /// Persisted blocks.
    pub blocks: usize,
    /// Distinct series over all blocks (a series in two blocks counts once).
    pub block_series: usize,
    /// Samples in persisted blocks.
    pub block_samples: u64,
    /// Bytes of persisted blocks on disk (index, chunks and meta).
    pub block_bytes: u64,
    /// Bytes of the write-ahead log on disk.
    pub wal_bytes: u64,
}

impl Stats {
    /// Bytes per sample on disk over the persisted blocks (0 when there are none).
    #[allow(clippy::cast_precision_loss)]
    pub fn bytes_per_sample(&self) -> f64 {
        if self.block_samples == 0 {
            0.0
        } else {
            self.block_bytes as f64 / self.block_samples as f64
        }
    }
}
