//! The metrics a node gives (`ctx.metrics`, ADR 0072), added up in the process and rendered with
//! the host's own families.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use blok_engine::{Measure, MeasureKind};

use super::{Family, Histogram, MAX_SERIES, OTHER, render_labels, write_histogram_series};

/// Metric names the nodes of one process may have: past it a new one is left out.
const MAX_FAMILIES: usize = 200;
const MAX_LABELS: usize = 10;
/// A longer label value is cut here.
const MAX_LABEL_BYTES: usize = 200;

/// Whether a metric of the app may have this name: lowercase letters, digits and `_`, not
/// starting with a digit or with `blok_`, which are the host's.
pub fn is_metric_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("blok_")
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

type Labels = Vec<(String, String)>;

#[derive(Debug)]
enum Series {
    Counts(BTreeMap<Labels, f64>),
    Gauges(BTreeMap<Labels, f64>),
    Times(BTreeMap<Labels, Histogram>),
}

impl Series {
    fn of(kind: MeasureKind) -> Self {
        match kind {
            MeasureKind::Count => Self::Counts(BTreeMap::new()),
            MeasureKind::Gauge => Self::Gauges(BTreeMap::new()),
            MeasureKind::Time => Self::Times(BTreeMap::new()),
        }
    }

    fn call(&self) -> &'static str {
        match self {
            Self::Counts(_) => "count",
            Self::Gauges(_) => "gauge",
            Self::Times(_) => "time",
        }
    }
}

#[derive(Debug)]
struct NodeFamily {
    /// The label names of its first measure: what the series past the limit carries.
    names: Vec<String>,
    series: Series,
}

/// The families of every node, by name.
#[derive(Debug, Default)]
pub(super) struct NodeMetrics {
    families: BTreeMap<String, NodeFamily>,
    /// Names something else writes in `/metrics` (blok.json `observability.metrics`).
    pub(super) taken: BTreeSet<String>,
    /// Names already refused once.
    refused: BTreeSet<String>,
}

impl NodeMetrics {
    /// Adds one measure. Why it was left out comes back only the first time for its name, so a
    /// wrong call in a busy node writes one line.
    pub(super) fn add(&mut self, measure: Measure) -> Option<String> {
        let name = measure.name.clone();
        let why = self.try_add(measure).err()?;
        let is_new = self.refused.len() < MAX_FAMILIES && self.refused.insert(name.clone());
        is_new.then(|| format!("{name:?} {why}"))
    }

    fn try_add(&mut self, measure: Measure) -> Result<(), String> {
        let Measure {
            kind,
            name,
            value,
            labels,
        } = measure;
        check(kind, &name, value, &labels)?;
        if self.taken.contains(&name) {
            return Err("is already a metric of blok.json observability.metrics".to_owned());
        }
        if self.families.len() >= MAX_FAMILIES && !self.families.contains_key(&name) {
            return Err(format!(
                "is one more than the {MAX_FAMILIES} names an app may have: put what changes in a label"
            ));
        }
        let family = self.families.entry(name).or_insert_with(|| NodeFamily {
            names: labels.iter().map(|(name, _)| name.clone()).collect(),
            series: Series::of(kind),
        });
        let labels = labels.into_iter().filter(|(_, v)| !v.is_empty()).map(cut);
        let labels = labels.collect();
        match (&mut family.series, kind) {
            (Series::Counts(map), MeasureKind::Count) => *slot(map, labels, &family.names) += value,
            (Series::Gauges(map), MeasureKind::Gauge) => *slot(map, labels, &family.names) = value,
            (Series::Times(map), MeasureKind::Time) => {
                slot(map, labels, &family.names).observe(value);
            }
            (series, _) => {
                return Err(format!(
                    "is a {} already, one name has one kind",
                    series.call()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn write(&self, out: &mut String, svc: &str) {
        for (name, family) in &self.families {
            match &family.series {
                Series::Counts(map) => write_values(out, svc, (name, "counter"), map),
                Series::Gauges(map) => write_values(out, svc, (name, "gauge"), map),
                Series::Times(map) => {
                    let _ = write!(out, "# HELP {name} {HELP}\n# TYPE {name} histogram\n");
                    for (labels, hist) in map {
                        let labels = render_labels(svc, &borrowed(labels));
                        write_histogram_series(out, name, &labels, hist);
                    }
                }
            }
        }
    }
}

const HELP: &str = "A metric of the app (ctx.metrics).";

fn write_values(
    out: &mut String,
    svc: &str,
    (name, kind): (&str, &str),
    map: &BTreeMap<Labels, f64>,
) {
    let mut family = Family::new(out, svc, name, kind, HELP);
    for (labels, value) in map {
        family.sample(&borrowed(labels), *value);
    }
}

fn borrowed(labels: &Labels) -> Vec<(&str, &str)> {
    labels
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

fn check(kind: MeasureKind, name: &str, value: f64, labels: &Labels) -> Result<(), String> {
    if !is_metric_name(name) {
        return Err("is not a metric name: lowercase letters, digits and _, not starting with a digit or with blok_".to_owned());
    }
    if !value.is_finite() || (value < 0.0 && kind != MeasureKind::Gauge) {
        return Err(format!("was given {value}: only a gauge goes below zero"));
    }
    if labels.len() > MAX_LABELS {
        return Err(format!("has more than {MAX_LABELS} labels"));
    }
    match labels.iter().find(|(label, _)| !is_label_name(label)) {
        Some((label, _)) => Err(format!(
            "has the label {label:?}: letters, digits and _, not starting with a digit or __, and not service or le"
        )),
        None => Ok(()),
    }
}

fn is_label_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "service" | "le")
        && !name.starts_with("__")
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn cut((name, mut value): (String, String)) -> (String, String) {
    if value.len() > MAX_LABEL_BYTES {
        value.truncate(value.floor_char_boundary(MAX_LABEL_BYTES));
    }
    (name, value)
}

/// The series of `labels`, or the `__other__` one once the family holds `MAX_SERIES`.
fn slot<'a, V: Default>(
    map: &'a mut BTreeMap<Labels, V>,
    labels: Labels,
    names: &[String],
) -> &'a mut V {
    let labels = if map.len() >= MAX_SERIES && !map.contains_key(&labels) {
        let other = names.iter().map(|name| (name.clone(), OTHER.to_owned()));
        other.collect()
    } else {
        labels
    };
    map.entry(labels).or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn measure(kind: MeasureKind, name: &str, value: f64, labels: &[(&str, &str)]) -> Measure {
        Measure {
            kind,
            name: name.to_owned(),
            value,
            labels: labels
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    fn text(metrics: &NodeMetrics) -> String {
        let mut out = String::new();
        metrics.write(&mut out, "shop");
        out
    }

    #[test]
    fn a_count_adds_a_gauge_replaces_and_a_time_fills_a_histogram() {
        let mut metrics = NodeMetrics::default();
        for value in [2.0, 3.0] {
            let paid = measure(MeasureKind::Count, "orders_paid", value, &[("plan", "pro")]);
            assert_eq!(metrics.add(paid), None);
            assert_eq!(
                metrics.add(measure(MeasureKind::Gauge, "seats", value, &[])),
                None
            );
            assert_eq!(
                metrics.add(measure(MeasureKind::Time, "quote_ms", value, &[])),
                None
            );
        }
        let text = text(&metrics);
        for line in [
            "# TYPE orders_paid counter",
            "orders_paid{service=\"shop\",plan=\"pro\"} 5",
            "# TYPE seats gauge",
            "seats{service=\"shop\"} 3",
            "# TYPE quote_ms histogram",
            "quote_ms_bucket{service=\"shop\",le=\"2.5\"} 1",
            "quote_ms_count{service=\"shop\"} 2",
        ] {
            assert!(text.contains(line), "{line} in\n{text}");
        }
    }

    #[test]
    fn a_label_without_a_limit_falls_into_other() {
        let mut metrics = NodeMetrics::default();
        for n in 0..MAX_SERIES + 50 {
            let user = n.to_string();
            let seen = measure(MeasureKind::Count, "visits", 1.0, &[("user", &user)]);
            assert_eq!(metrics.add(seen), None);
        }
        let text = text(&metrics);
        assert!(text.contains("visits{service=\"shop\",user=\"__other__\"} 50"));
        assert_eq!(text.lines().count(), 2 + MAX_SERIES + 1);
    }

    #[test]
    fn a_wrong_measure_is_left_out_and_said_once() {
        let mut metrics = NodeMetrics::default();
        metrics.taken.insert("unpaid".to_owned());
        assert_eq!(
            metrics.add(measure(MeasureKind::Count, "ok", 1.0, &[])),
            None
        );
        for (kind, name, value, labels) in [
            (MeasureKind::Count, "Orders paid", 1.0, vec![]),
            (MeasureKind::Count, "blok_runs", 1.0, vec![]),
            (MeasureKind::Count, "minus", -1.0, vec![]),
            (MeasureKind::Count, "labelled", 1.0, vec![("le", "1")]),
            (MeasureKind::Count, "labelled_too", 1.0, vec![("a-b", "1")]),
            (MeasureKind::Gauge, "ok", 1.0, vec![]),
            (MeasureKind::Gauge, "unpaid", 1.0, vec![]),
        ] {
            let wrong = measure(kind, name, value, &labels);
            assert!(metrics.add(wrong.clone()).unwrap().contains(name));
            assert_eq!(metrics.add(wrong), None, "{name} said twice");
        }
        assert_eq!(text(&metrics).lines().count(), 3);
    }

    #[test]
    fn a_name_made_from_data_stops_at_the_limit() {
        let mut metrics = NodeMetrics::default();
        for n in 0..MAX_FAMILIES + 5 {
            metrics.add(measure(MeasureKind::Count, &format!("m_{n}"), 1.0, &[]));
        }
        assert_eq!(metrics.families.len(), MAX_FAMILIES);
    }
}
