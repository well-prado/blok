#![allow(unknown_lints, clippy::assert_is_empty)]
//! Parity with Prometheus (ADR 0047 "The bar"): every value equal to what Prometheus 3.5's
//! `promtool` computed on the same data, within a relative 1e-9. Fixtures and expectations come from
//! `scripts/regen-parity.py` (see `tests/README.md`).
#![allow(clippy::float_cmp, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;

use blok_promql::{
    Labels, MemorySource, QueryResult, Series, instant_query, range_query, stale_nan,
};
use serde_json::Value;

fn load_source() -> MemorySource {
    let text = include_str!("fixtures/parity_series.json");
    let doc: Value = serde_json::from_str(text).unwrap();
    let interval = doc["interval_ms"].as_i64().unwrap();
    let mut src = MemorySource::new();
    for s in doc["series"].as_array().unwrap() {
        let labels: Labels = serde_json::from_value(s["labels"].clone()).unwrap();
        let mut samples = Vec::new();
        for (i, v) in s["values"].as_array().unwrap().iter().enumerate() {
            let t = i64::try_from(i).unwrap() * interval;
            match v {
                Value::Null => {}
                Value::String(m) if m == "stale" => samples.push((t, stale_nan())),
                v => samples.push((t, v.as_f64().unwrap())),
            }
        }
        src.add(Series { labels, samples });
    }
    src
}

struct Case {
    expr: String,
    eval_ms: i64,
    samples: BTreeMap<Labels, f64>,
}

fn load_cases() -> (Vec<Case>, i64, i64) {
    let doc: Value = serde_json::from_str(include_str!("fixtures/parity_expected.json")).unwrap();
    let cases = doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| Case {
            expr: c["expr"].as_str().unwrap().to_string(),
            eval_ms: c["eval_ms"].as_i64().unwrap(),
            samples: c["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| {
                    let labels: Labels = serde_json::from_value(s["labels"].clone()).unwrap();
                    (labels, s["value"].as_str().unwrap().parse::<f64>().unwrap())
                })
                .collect(),
        })
        .collect();
    (
        cases,
        doc["range_step_ms"].as_i64().unwrap(),
        doc["range_end_ms"].as_i64().unwrap(),
    )
}

fn close(a: f64, b: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return a.is_nan() && b.is_nan();
    }
    if a.is_infinite() || b.is_infinite() {
        return a == b;
    }
    a == b || (a - b).abs() <= 1e-9 * a.abs().max(b.abs())
}

fn as_map(r: QueryResult) -> BTreeMap<Labels, f64> {
    match r {
        QueryResult::Scalar { value, .. } => BTreeMap::from([(Labels::new(), value)]),
        QueryResult::Vector(v) => v.into_iter().map(|s| (s.labels, s.value)).collect(),
        QueryResult::Matrix(_) => panic!("instant query answered a matrix"),
    }
}

fn diff(
    what: &str,
    want: &BTreeMap<Labels, f64>,
    got: &BTreeMap<Labels, f64>,
    out: &mut Vec<String>,
) {
    for (l, w) in want {
        match got.get(l) {
            Some(g) if close(*w, *g) => {}
            Some(g) => out.push(format!("{what} {l:?}: prometheus {w:e}, blok {g:e}")),
            None => out.push(format!("{what} {l:?}: missing (prometheus {w:e})")),
        }
    }
    for (l, g) in got {
        if !want.contains_key(l) {
            out.push(format!("{what} {l:?}: extra {g:e}"));
        }
    }
}

#[test]
fn instant_queries_match_prometheus() {
    let src = load_source();
    let (cases, _, _) = load_cases();
    assert!(cases.len() > 1000);
    let mut errors = Vec::new();
    for c in &cases {
        let got = as_map(
            instant_query(&src, &c.expr, c.eval_ms).unwrap_or_else(|e| panic!("{}: {e}", c.expr)),
        );
        diff(
            &format!("{} @ {}", c.expr, c.eval_ms),
            &c.samples,
            &got,
            &mut errors,
        );
    }
    assert!(
        errors.is_empty(),
        "{} mismatches:\n{}",
        errors.len(),
        errors.join("\n")
    );
}

#[test]
fn range_queries_match_prometheus() {
    let src = load_source();
    let (cases, step, end) = load_cases();
    let mut by_expr: BTreeMap<&str, Vec<&Case>> = BTreeMap::new();
    for c in cases.iter().filter(|c| c.eval_ms % step == 0) {
        by_expr.entry(c.expr.as_str()).or_default().push(c);
    }
    let mut errors = Vec::new();
    for (expr, cases) in by_expr {
        let QueryResult::Matrix(m) = range_query(&src, expr, 0, end, step).unwrap() else {
            panic!("{expr}: a range query answers a matrix");
        };
        for c in cases {
            let got: BTreeMap<Labels, f64> = m
                .iter()
                .filter_map(|s| {
                    let p = s.samples.iter().find(|(t, _)| *t == c.eval_ms)?;
                    Some((s.labels.clone(), p.1))
                })
                .collect();
            diff(
                &format!("range {expr} @ {}", c.eval_ms),
                &c.samples,
                &got,
                &mut errors,
            );
        }
    }
    assert!(
        errors.is_empty(),
        "{} mismatches:\n{}",
        errors.len(),
        errors.join("\n")
    );
}
