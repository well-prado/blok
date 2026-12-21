//! `sum`, `avg`, `max`, `min`, `count` with `by`/`without`, as Prometheus 3 computes them
//! (Kahan-Neumaier sums, incremental mean only once a sum overflows).

use std::collections::BTreeMap;

use super::Sample;
use crate::ast::{AggOp, Grouping};
use crate::model::{Labels, METRIC_NAME};

#[derive(Debug, Default)]
struct Group {
    value: f64,
    kahan_c: f64,
    mean: f64,
    count: f64,
    incremental_mean: bool,
}

/// Prometheus' `kahanSumInc`.
pub(crate) fn kahan_sum_inc(inc: f64, sum: f64, c: f64) -> (f64, f64) {
    let t = sum + inc;
    let c = if t.is_infinite() {
        0.0
    } else if sum.abs() >= inc.abs() {
        c + ((sum - t) + inc)
    } else {
        c + ((inc - t) + sum)
    };
    (t, c)
}

fn group_labels(grouping: &Grouping, labels: &Labels) -> Labels {
    match grouping {
        Grouping::By(keep) => labels
            .iter()
            .filter(|(k, _)| keep.iter().any(|l| l == *k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        Grouping::Without(drop) => labels
            .iter()
            .filter(|(k, _)| k.as_str() != METRIC_NAME && !drop.iter().any(|l| l == *k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

fn add(op: AggOp, g: &mut Group, f: f64) {
    match op {
        AggOp::Sum => (g.value, g.kahan_c) = kahan_sum_inc(f, g.value, g.kahan_c),
        AggOp::Avg => {
            g.count += 1.0;
            if !g.incremental_mean {
                let (v, c) = kahan_sum_inc(f, g.value, g.kahan_c);
                if !v.is_infinite() {
                    (g.value, g.kahan_c) = (v, c);
                    return;
                }
                g.incremental_mean = true;
                g.mean = g.value / (g.count - 1.0);
                g.kahan_c /= g.count - 1.0;
            }
            let q = (g.count - 1.0) / g.count;
            (g.mean, g.kahan_c) = kahan_sum_inc(f / g.count, q * g.mean, q * g.kahan_c);
        }
        AggOp::Max => {
            if g.value < f || g.value.is_nan() {
                g.value = f;
            }
        }
        AggOp::Min => {
            if g.value > f || g.value.is_nan() {
                g.value = f;
            }
        }
        AggOp::Count => g.count += 1.0,
    }
}

fn finish(op: AggOp, g: &Group) -> f64 {
    match op {
        AggOp::Sum => g.value + g.kahan_c,
        AggOp::Avg if g.incremental_mean => g.mean + g.kahan_c,
        AggOp::Avg => g.value / g.count + g.kahan_c / g.count,
        AggOp::Count => g.count,
        AggOp::Max | AggOp::Min => g.value,
    }
}

pub(super) fn eval(op: AggOp, grouping: &Grouping, input: Vec<Sample>) -> Vec<Sample> {
    let mut groups: BTreeMap<Labels, Group> = BTreeMap::new();
    for s in input {
        let key = group_labels(grouping, &s.labels);
        match groups.get_mut(&key) {
            Some(g) => add(op, g, s.value),
            None => {
                groups.insert(
                    key,
                    Group {
                        value: s.value,
                        mean: s.value,
                        count: 1.0,
                        ..Group::default()
                    },
                );
            }
        }
    }
    groups
        .into_iter()
        .map(|(labels, g)| Sample {
            value: finish(op, &g),
            labels,
        })
        .collect()
}
