//! What a query reads: label matchers, series and the [`SeriesSource`] that stores them.

use std::collections::BTreeMap;

use regex::Regex;

use crate::Error;

/// A series' labels, `__name__` included, sorted by name. A label with an empty value is the same
/// as no label (as in Prometheus).
pub type Labels = BTreeMap<String, String>;

/// The label holding the metric name.
pub const METRIC_NAME: &str = "__name__";

/// The bit pattern Prometheus writes as a staleness marker: a NaN that ends a series.
pub const STALE_NAN_BITS: u64 = 0x7ff0_0000_0000_0002;

/// The staleness marker as a value.
pub fn stale_nan() -> f64 {
    f64::from_bits(STALE_NAN_BITS)
}

/// Whether a stored value is the staleness marker (an ordinary NaN is not).
pub fn is_stale(value: f64) -> bool {
    value.to_bits() == STALE_NAN_BITS
}

/// How a matcher compares a label's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchOp {
    /// `=`
    Eq,
    /// `!=`
    Neq,
    /// `=~`, an RE2 regex anchored at both ends.
    Re,
    /// `!~`
    Nre,
}

impl MatchOp {
    /// The operator as PromQL writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Neq => "!=",
            Self::Re => "=~",
            Self::Nre => "!~",
        }
    }
}

/// One label matcher of a selector, e.g. `status=~"ok|error"`. A missing label matches as `""`.
#[derive(Debug, Clone)]
pub struct Matcher {
    name: String,
    op: MatchOp,
    value: String,
    re: Option<Regex>,
}

impl PartialEq for Matcher {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.op == other.op && self.value == other.value
    }
}

impl Matcher {
    /// A matcher; a regex is compiled anchored (`^(?s:value)$`) as Prometheus does.
    pub fn new(
        name: impl Into<String>,
        op: MatchOp,
        value: impl Into<String>,
    ) -> Result<Self, Error> {
        let value = value.into();
        let re = match op {
            MatchOp::Re | MatchOp::Nre => {
                Some(Regex::new(&format!("^(?s:{value})$")).map_err(|e| {
                    Error::Parse(format!("invalid regular expression {value:?}: {e}"))
                })?)
            }
            MatchOp::Eq | MatchOp::Neq => None,
        };
        Ok(Self {
            name: name.into(),
            op,
            value,
            re,
        })
    }

    /// `name="value"`.
    pub fn equal(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            op: MatchOp::Eq,
            value: value.into(),
            re: None,
        }
    }

    /// The label name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The operator.
    pub fn op(&self) -> MatchOp {
        self.op
    }

    /// The value or regex source as written.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Whether a label value (`""` for a missing label) matches.
    pub fn matches(&self, value: &str) -> bool {
        match (self.op, &self.re) {
            (MatchOp::Eq, _) => value == self.value,
            (MatchOp::Neq, _) => value != self.value,
            (MatchOp::Re, Some(re)) => re.is_match(value),
            (MatchOp::Nre, Some(re)) => !re.is_match(value),
            (MatchOp::Re | MatchOp::Nre, None) => false,
        }
    }

    /// Whether every matcher matches a label set.
    pub fn matches_all(matchers: &[Matcher], labels: &Labels) -> bool {
        matchers
            .iter()
            .all(|m| m.matches(labels.get(&m.name).map_or("", String::as_str)))
    }
}

/// One series: its labels and its samples `(unix ms, value)` in time order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Series {
    /// Labels, `__name__` included.
    pub labels: Labels,
    /// Samples in ascending time; a staleness marker is a sample with [`stale_nan`].
    pub samples: Vec<(i64, f64)>,
}

/// Where a query reads series from: the TSDB in `blokctl serve`, a [`MemorySource`] in tests.
pub trait SeriesSource {
    /// Every series matching all `matchers`, with its samples whose time is in
    /// `[start_ms, end_ms]` (both ends included). Series with no sample there may be left out.
    fn select(
        &self,
        matchers: &[Matcher],
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Series>, Error>;
}

/// Series kept in memory: the source of the tests and of small fixtures.
#[derive(Debug, Clone, Default)]
pub struct MemorySource {
    series: Vec<Series>,
}

impl MemorySource {
    /// An empty source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a series; samples are sorted by time.
    pub fn add(&mut self, mut series: Series) {
        series.samples.sort_by_key(|s| s.0);
        series.labels.retain(|_, v| !v.is_empty());
        self.series.push(series);
    }

    /// Adds one sample to the series with these labels, creating it.
    pub fn push(&mut self, labels: &Labels, t_ms: i64, value: f64) {
        let mut labels = labels.clone();
        labels.retain(|_, v| !v.is_empty());
        if let Some(s) = self.series.iter_mut().find(|s| s.labels == labels) {
            let at = s.samples.partition_point(|x| x.0 <= t_ms);
            s.samples.insert(at, (t_ms, value));
        } else {
            self.series.push(Series {
                labels,
                samples: vec![(t_ms, value)],
            });
        }
    }

    /// Every series held.
    pub fn series(&self) -> &[Series] {
        &self.series
    }
}

impl SeriesSource for MemorySource {
    fn select(
        &self,
        matchers: &[Matcher],
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Series>, Error> {
        Ok(self
            .series
            .iter()
            .filter(|s| Matcher::matches_all(matchers, &s.labels))
            .map(|s| Series {
                labels: s.labels.clone(),
                samples: s
                    .samples
                    .iter()
                    .filter(|(t, _)| *t >= start_ms && *t <= end_ms)
                    .copied()
                    .collect(),
            })
            .filter(|s| !s.samples.is_empty())
            .collect())
    }
}

/// Builds a label set from pairs; handy in tests and servers.
pub fn labels<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Labels {
    pairs
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}
