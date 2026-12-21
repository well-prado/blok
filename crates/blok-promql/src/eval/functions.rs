//! `rate`, `irate`, `increase`, `delta`, `idelta` and `histogram_quantile`, ported from
//! Prometheus 3 (`promql/functions.go`, `promql/quantile.go`).

use std::collections::BTreeMap;

use super::{Evaluator, Sample, Value, drop_name, type_error, unique};
use crate::Error;
use crate::ast::{Expr, Func};
use crate::model::Labels;
use crate::quantile::{Bucket, bucket_quantile};

pub(super) fn eval(ev: &Evaluator, func: Func, args: &[Expr], t: i64) -> Result<Value, Error> {
    if func == Func::HistogramQuantile {
        let (Some(q), Some(v)) = (args.first(), args.get(1)) else {
            return Err(type_error("histogram_quantile"));
        };
        let (Value::Scalar(q), Value::Vector(v)) = (ev.eval(q, t)?, ev.eval(v, t)?) else {
            return Err(type_error("histogram_quantile"));
        };
        return unique(histogram_quantile(q, v)).map(Value::Vector);
    }
    let Some(Expr::Range { selector, range_ms }) = args.first() else {
        return Err(type_error("a range function"));
    };
    let range_end = t - selector.offset_ms;
    let range_start = range_end - range_ms;
    let out = ev
        .range(selector, *range_ms, t)
        .into_iter()
        .filter_map(|s| {
            let value = match func {
                Func::Rate => extrapolated_rate(&s.samples, range_start, range_end, true, true),
                Func::Increase => {
                    extrapolated_rate(&s.samples, range_start, range_end, true, false)
                }
                Func::Delta => extrapolated_rate(&s.samples, range_start, range_end, false, false),
                Func::Irate => instant_value(&s.samples, true),
                Func::Idelta | Func::HistogramQuantile => instant_value(&s.samples, false),
            }?;
            Some(Sample {
                labels: drop_name(s.labels),
                value,
            })
        })
        .collect();
    unique(out).map(Value::Vector)
}

/// Prometheus' `extrapolatedRate` for float samples in `(range_start, range_end]`.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn extrapolated_rate(
    samples: &[(i64, f64)],
    range_start: i64,
    range_end: i64,
    is_counter: bool,
    is_rate: bool,
) -> Option<f64> {
    if samples.len() < 2 {
        return None;
    }
    let (first_t, first_v) = *samples.first()?;
    let (last_t, last_v) = *samples.last()?;
    let mut result = last_v - first_v;
    if is_counter {
        let mut prev = first_v;
        for &(_, v) in samples.get(1..)? {
            if v < prev {
                result += prev;
            }
            prev = v;
        }
    }
    let mut to_start = (first_t - range_start) as f64 / 1000.0;
    let mut to_end = (range_end - last_t) as f64 / 1000.0;
    let sampled_interval = (last_t - first_t) as f64 / 1000.0;
    let avg = sampled_interval / (samples.len() - 1) as f64;
    let threshold = avg * 1.1;
    let mut interval = sampled_interval;
    if to_start >= threshold {
        to_start = avg / 2.0;
    }
    if is_counter && result > 0.0 && first_v >= 0.0 {
        let to_zero = sampled_interval * (first_v / result);
        if to_zero < to_start {
            to_start = to_zero;
        }
    }
    interval += to_start;
    if to_end >= threshold {
        to_end = avg / 2.0;
    }
    interval += to_end;
    let mut factor = interval / sampled_interval;
    if is_rate {
        factor /= (range_end - range_start) as f64 / 1000.0;
    }
    Some(result * factor)
}

/// Prometheus' `instantValue` (`irate` when `is_rate`, else `idelta`).
#[allow(clippy::cast_precision_loss)]
pub(crate) fn instant_value(samples: &[(i64, f64)], is_rate: bool) -> Option<f64> {
    let n = samples.len();
    if n < 2 {
        return None;
    }
    let (t0, v0) = *samples.get(n - 2)?;
    let (t1, v1) = *samples.get(n - 1)?;
    let interval = t1 - t0;
    if interval == 0 {
        return None;
    }
    // A counter reset leaves the last value as the increase.
    let mut result = if is_rate && v1 < v0 { v1 } else { v1 - v0 };
    if is_rate {
        result /= interval as f64 / 1000.0;
    }
    Some(result)
}

/// `histogram_quantile(q, v)` over classic buckets: series grouped by their labels without `le`
/// and `__name__`; a series whose `le` does not parse is left out.
fn histogram_quantile(q: f64, v: Vec<Sample>) -> Vec<Sample> {
    let mut groups: BTreeMap<Labels, Vec<Bucket>> = BTreeMap::new();
    for s in v {
        let Some(upper) = s.labels.get("le").and_then(|le| parse_go_float(le)) else {
            continue;
        };
        let mut key = drop_name(s.labels);
        key.remove("le");
        groups.entry(key).or_default().push(Bucket {
            upper,
            count: s.value,
        });
    }
    groups
        .into_iter()
        .map(|(labels, mut buckets)| Sample {
            labels,
            value: bucket_quantile(q, &mut buckets),
        })
        .collect()
}

/// Go's `strconv.ParseFloat` for the values an `le` label holds (`+Inf`, `inf`, `1e3`, `0.5`).
pub(crate) fn parse_go_float(s: &str) -> Option<f64> {
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        "nan" => Some(f64::NAN),
        _ if lower.contains("inf") || lower.contains("nan") => None,
        _ => s.parse().ok(),
    }
}
