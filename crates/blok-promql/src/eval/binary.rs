//! Arithmetic, comparisons (one-to-one matching only) and set operators, ported from
//! Prometheus 3's `VectorBinop`, `VectorscalarBinop`, `scalarBinop`, `VectorAnd`, `VectorOr` and
//! `VectorUnless`.

use std::collections::{BTreeMap, BTreeSet};

use super::{Sample, Value, drop_name, type_error, unique};
use crate::Error;
use crate::ast::{BinOp, VectorMatching};
use crate::model::{Labels, METRIC_NAME};

fn arith(op: BinOp, l: f64, r: f64) -> f64 {
    match op {
        BinOp::Add => l + r,
        BinOp::Sub => l - r,
        BinOp::Mul => l * r,
        BinOp::Div => l / r,
        BinOp::Mod => l % r,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            if compare(op, l, r) { 1.0 } else { 0.0 }
        }
        // Set operators never reach here: the parser keeps them between vectors.
        BinOp::And | BinOp::Or | BinOp::Unless => l,
    }
}

fn compare(op: BinOp, l: f64, r: f64) -> bool {
    #[allow(clippy::float_cmp)]
    match op {
        BinOp::Eq => l == r,
        BinOp::Ne => l != r,
        BinOp::Lt => l < r,
        BinOp::Le => l <= r,
        BinOp::Gt => l > r,
        BinOp::Ge => l >= r,
        BinOp::Add
        | BinOp::Sub
        | BinOp::Mul
        | BinOp::Div
        | BinOp::Mod
        | BinOp::And
        | BinOp::Or
        | BinOp::Unless => true,
    }
}

/// The value of one pair of elements, or `None` when a comparison filters it out.
fn elem(op: BinOp, l: f64, r: f64, return_bool: bool) -> Option<f64> {
    if !op.is_comparison() {
        return Some(arith(op, l, r));
    }
    let keep = compare(op, l, r);
    if return_bool {
        Some(if keep { 1.0 } else { 0.0 })
    } else {
        keep.then_some(l)
    }
}

pub(super) fn eval(
    op: BinOp,
    l: Value,
    r: Value,
    return_bool: bool,
    matching: &VectorMatching,
) -> Result<Value, Error> {
    match (l, r) {
        (Value::Scalar(a), Value::Scalar(b)) => Ok(Value::Scalar(arith(op, a, b))),
        (Value::Vector(v), Value::Scalar(s)) => vector_scalar(op, v, s, false, return_bool),
        (Value::Scalar(s), Value::Vector(v)) => vector_scalar(op, v, s, true, return_bool),
        (Value::Vector(a), Value::Vector(b)) if op.is_set() => {
            Ok(Value::Vector(set_operation(op, a, b, matching)))
        }
        (Value::Vector(a), Value::Vector(b)) => vector_vector(op, a, &b, return_bool, matching),
        _ => Err(type_error("binary expression")),
    }
}

fn vector_scalar(
    op: BinOp,
    v: Vec<Sample>,
    s: f64,
    swap: bool,
    return_bool: bool,
) -> Result<Value, Error> {
    let drop = !op.is_comparison() || return_bool;
    let out: Vec<Sample> = v
        .into_iter()
        .filter_map(|x| {
            let (l, r) = if swap { (s, x.value) } else { (x.value, s) };
            let mut value = elem(op, l, r, return_bool)?;
            // A filter keeps the vector's own value even when the scalar is on the left.
            if op.is_comparison() && !return_bool {
                value = x.value;
            }
            let labels = if drop { drop_name(x.labels) } else { x.labels };
            Some(Sample { labels, value })
        })
        .collect();
    if drop {
        unique(out).map(Value::Vector)
    } else {
        Ok(Value::Vector(out))
    }
}

fn signature(labels: &Labels, m: &VectorMatching) -> Labels {
    labels
        .iter()
        .filter(|(k, _)| {
            if m.on {
                m.labels.iter().any(|l| l == *k)
            } else {
                k.as_str() != METRIC_NAME && !m.labels.iter().any(|l| l == *k)
            }
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// `and`, `or`, `unless`: elements chosen by whether their match group is on the other side, each
/// kept whole (name and value), as Prometheus' `VectorAnd`, `VectorOr` and `VectorUnless`.
fn set_operation(op: BinOp, lhs: Vec<Sample>, rhs: Vec<Sample>, m: &VectorMatching) -> Vec<Sample> {
    let groups = |side: &[Sample]| -> BTreeSet<Labels> {
        side.iter().map(|s| signature(&s.labels, m)).collect()
    };
    if op == BinOp::Or {
        let left = groups(&lhs);
        let added = rhs
            .into_iter()
            .filter(|s| !left.contains(&signature(&s.labels, m)));
        return lhs.into_iter().chain(added).collect();
    }
    let right = groups(&rhs);
    lhs.into_iter()
        .filter(|s| right.contains(&signature(&s.labels, m)) == (op == BinOp::And))
        .collect()
}

fn vector_vector(
    op: BinOp,
    lhs: Vec<Sample>,
    rhs: &[Sample],
    return_bool: bool,
    m: &VectorMatching,
) -> Result<Value, Error> {
    if lhs.is_empty() || rhs.is_empty() {
        return Ok(Value::Vector(Vec::new()));
    }
    let mut right: BTreeMap<Labels, f64> = BTreeMap::new();
    for s in rhs {
        if right.insert(signature(&s.labels, m), s.value).is_some() {
            return Err(Error::Eval(
                "found duplicate series for the match group on the right hand-side of the operation; many-to-many matching not allowed: matching labels must be unique on one side".into(),
            ));
        }
    }
    let mut matched = BTreeSet::new();
    let mut out = Vec::new();
    for s in lhs {
        let sig = signature(&s.labels, m);
        let Some(&r) = right.get(&sig) else {
            continue;
        };
        let Some(value) = elem(op, s.value, r, return_bool) else {
            continue;
        };
        if !matched.insert(sig) {
            return Err(Error::Eval(
                "multiple matches for labels: many-to-one matching must be explicit (group_left/group_right)".into(),
            ));
        }
        let mut labels = s.labels;
        if !op.is_comparison() || return_bool {
            labels.remove(METRIC_NAME);
        }
        if m.on {
            labels.retain(|k, _| m.labels.iter().any(|l| l == k));
        } else {
            labels.retain(|k, _| !m.labels.iter().any(|l| l == k));
        }
        out.push(Sample { labels, value });
    }
    unique(out).map(Value::Vector)
}
