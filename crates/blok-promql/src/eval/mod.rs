//! Evaluation at one timestamp, with Prometheus semantics, over data fetched once per selector.

mod aggregate;
mod binary;
mod functions;

pub(crate) use functions::parse_go_float;

use std::collections::BTreeSet;

use crate::Error;
use crate::ast::{Expr, Selector};
use crate::model::{Labels, METRIC_NAME, Series, SeriesSource, is_stale};

/// One element of an instant vector.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sample {
    pub labels: Labels,
    pub value: f64,
}

/// What an expression evaluates to at one timestamp.
#[derive(Debug, Clone)]
pub(crate) enum Value {
    Scalar(f64),
    Vector(Vec<Sample>),
    Matrix(Vec<Series>),
}

/// The series of every selector of a query, fetched once for the whole query window.
#[derive(Debug)]
pub(crate) struct Evaluator {
    data: Vec<Vec<Series>>,
    lookback_ms: i64,
}

/// Visits every selector with the time span before an evaluation time it reads.
fn selectors<'e>(expr: &'e Expr, out: &mut Vec<(&'e Selector, i64)>) {
    match expr {
        Expr::Number(_) => {}
        Expr::Selector(s) => out.push((s, -1)),
        Expr::Range { selector, range_ms } => out.push((selector, *range_ms)),
        Expr::Neg(e) | Expr::Aggregate { expr: e, .. } => selectors(e, out),
        Expr::Binary { lhs, rhs, .. } => {
            selectors(lhs, out);
            selectors(rhs, out);
        }
        Expr::Call { args, .. } => args.iter().for_each(|a| selectors(a, out)),
    }
}

impl Evaluator {
    /// Fetches the data of every selector for evaluations between `start_ms` and `end_ms`.
    pub fn load(
        source: &dyn SeriesSource,
        expr: &Expr,
        start_ms: i64,
        end_ms: i64,
        lookback_ms: i64,
    ) -> Result<Self, Error> {
        let mut sels = Vec::new();
        selectors(expr, &mut sels);
        let mut data = vec![Vec::new(); sels.iter().map(|(s, _)| s.id + 1).max().unwrap_or(0)];
        for (sel, range) in sels {
            let span = if range < 0 { lookback_ms } else { range };
            let from = start_ms.saturating_sub(sel.offset_ms).saturating_sub(span);
            let to = end_ms.saturating_sub(sel.offset_ms);
            let mut series = source.select(&sel.matchers, from, to)?;
            for s in &mut series {
                s.labels.retain(|_, v| !v.is_empty());
                s.samples.sort_by_key(|x| x.0);
            }
            // Storage order: series sorted by their label sets, as Prometheus' Select returns them.
            series.sort_by(|a, b| a.labels.cmp(&b.labels));
            if let Some(slot) = data.get_mut(sel.id) {
                *slot = series;
            }
        }
        Ok(Self { data, lookback_ms })
    }

    /// Over points already worked out: selector `n` reads the `n`th, exactly at each time.
    pub fn given(data: Vec<Vec<Series>>) -> Self {
        Self {
            data,
            lookback_ms: 1,
        }
    }

    fn series_of(&self, sel: &Selector) -> &[Series] {
        self.data.get(sel.id).map_or(&[], Vec::as_slice)
    }

    /// The instant vector of a selector at `t`: each series' latest sample within the lookback
    /// delta (left-open), unless it is a staleness marker.
    fn instant(&self, sel: &Selector, t: i64) -> Vec<Sample> {
        let ref_t = t - sel.offset_ms;
        self.series_of(sel)
            .iter()
            .filter_map(|s| {
                let idx = s.samples.partition_point(|x| x.0 <= ref_t);
                let &(st, v) = s.samples.get(idx.checked_sub(1)?)?;
                (st > ref_t - self.lookback_ms && !is_stale(v)).then(|| Sample {
                    labels: s.labels.clone(),
                    value: v,
                })
            })
            .collect()
    }

    /// The samples of each series in `(t - offset - range, t - offset]`, staleness markers left out.
    pub(crate) fn range(&self, sel: &Selector, range_ms: i64, t: i64) -> Vec<Series> {
        let max_t = t - sel.offset_ms;
        let min_t = max_t - range_ms;
        self.series_of(sel)
            .iter()
            .filter_map(|s| {
                let lo = s.samples.partition_point(|x| x.0 <= min_t);
                let hi = s.samples.partition_point(|x| x.0 <= max_t);
                let samples: Vec<(i64, f64)> = s
                    .samples
                    .get(lo..hi)?
                    .iter()
                    .filter(|(_, v)| !is_stale(*v))
                    .copied()
                    .collect();
                (!samples.is_empty()).then(|| Series {
                    labels: s.labels.clone(),
                    samples,
                })
            })
            .collect()
    }

    /// Evaluates an expression at `t`.
    pub fn eval(&self, expr: &Expr, t: i64) -> Result<Value, Error> {
        match expr {
            Expr::Number(n) => Ok(Value::Scalar(*n)),
            Expr::Selector(sel) => Ok(Value::Vector(self.instant(sel, t))),
            Expr::Range { selector, range_ms } => {
                Ok(Value::Matrix(self.range(selector, *range_ms, t)))
            }
            Expr::Neg(e) => match self.eval(e, t)? {
                Value::Scalar(v) => Ok(Value::Scalar(-v)),
                Value::Vector(v) => {
                    let out = v
                        .into_iter()
                        .map(|s| Sample {
                            labels: drop_name(s.labels),
                            value: -s.value,
                        })
                        .collect();
                    unique(out).map(Value::Vector)
                }
                Value::Matrix(_) => Err(type_error("unary minus")),
            },
            Expr::Binary {
                op,
                lhs,
                rhs,
                return_bool,
                matching,
            } => {
                let l = self.eval(lhs, t)?;
                let r = self.eval(rhs, t)?;
                binary::eval(*op, l, r, *return_bool, matching)
            }
            Expr::Aggregate { op, grouping, expr } => match self.eval(expr, t)? {
                Value::Vector(v) => Ok(Value::Vector(aggregate::eval(*op, grouping, v))),
                _ => Err(type_error("aggregation")),
            },
            Expr::Call { func, args } => functions::eval(self, *func, args, t),
        }
    }
}

pub(crate) fn type_error(what: &str) -> Error {
    Error::Eval(format!("unexpected operand type in {what}"))
}

/// Labels without `__name__`.
pub(crate) fn drop_name(mut labels: Labels) -> Labels {
    labels.remove(METRIC_NAME);
    labels
}

/// Prometheus refuses a vector holding two series with the same labels (once names are dropped).
pub(crate) fn unique(v: Vec<Sample>) -> Result<Vec<Sample>, Error> {
    let mut seen = BTreeSet::new();
    for s in &v {
        if !seen.insert(&s.labels) {
            return Err(Error::Eval(
                "vector cannot contain metrics with the same labelset".into(),
            ));
        }
    }
    Ok(v)
}
