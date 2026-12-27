//! How an answer is scored, from 0 to 1. Everything here is pure; a metric with a `node` is called
//! by `bench` and only read here.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::node_test::subset_mismatch;

/// Texts are compared up to here: the comparison takes the product of their lengths.
const LONGEST: usize = 4_000;

/// One way to score. Exactly one of `equal`, `similar`, `fields`, `called` and `node` is there; the
/// first four name a place of the workflow's result (`label`, `order.items.0`, `""` for all of it).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Metric {
    /// 1 when the value is the expected one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equal: Option<String>,
    /// How close two texts are, by the characters to change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similar: Option<String>,
    /// The share of the expected object's fields that the answer has right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<String>,
    /// The tools called against the expected ones, in any order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called: Option<String>,
    /// A node or workflow that gives the score, such as a model that judges: it gets `{input,
    /// output, expected}` with what `with` adds, and answers `{score, why?}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<String, Value>,
    /// The connections of `node`, by handle.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connect: BTreeMap<String, String>,
    /// Where the expected value is, when not at the same place of `expected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    /// The least this metric may average, in place of `--min`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
}

/// A score and, when it is not whole, why.
pub(crate) type Scored = (f64, Option<String>);

impl Metric {
    pub(crate) fn problem(&self) -> Option<String> {
        let kinds = [
            &self.equal,
            &self.similar,
            &self.fields,
            &self.called,
            &self.node,
        ];
        if kinds.iter().filter(|kind| kind.is_some()).count() != 1 {
            return Some("takes one of equal, similar, fields, called and node.".to_owned());
        }
        if self.node.is_none() && !(self.with.is_empty() && self.connect.is_empty()) {
            return Some("has \"with\" or \"connect\", which go with \"node\".".to_owned());
        }
        if self.node.is_some() && self.expected.is_some() {
            return Some(
                "has \"expected\", and a \"node\" gets the whole expected value.".to_owned(),
            );
        }
        let out = self.min.is_some_and(|min| !(0.0..=1.0).contains(&min));
        out.then(|| "has a \"min\" that is not from 0 to 1.".to_owned())
    }

    /// The score of `output`, or `None` when the case expects nothing here.
    pub(crate) fn score(&self, output: &Value, expected: &Value) -> Option<Scored> {
        type Compare = fn(&Value, &Value) -> Scored;
        let kinds: [(&Option<String>, Compare); 4] = [
            (&self.equal, equal),
            (&self.similar, similar),
            (&self.fields, fields),
            (&self.called, called),
        ];
        let (path, compare) = kinds
            .into_iter()
            .find_map(|(path, compare)| Some((path.as_deref()?, compare)))?;
        let want = at(expected, self.expected.as_deref().unwrap_or(path))?;
        Some(compare(at(output, path).unwrap_or(&Value::Null), want))
    }
}

/// The value at `a.b.0`; `""` is all of it.
fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return (!value.is_null()).then_some(value);
    }
    path.split('.').try_fold(value, |value, part| match value {
        Value::Array(items) => items.get(part.parse::<usize>().ok()?),
        _ => value.get(part),
    })
}

/// `subset_mismatch` both ways: the same, but `1` and `1.0` are one number.
fn same(a: &Value, b: &Value) -> bool {
    subset_mismatch(a, b, "").is_none() && subset_mismatch(b, a, "").is_none()
}

fn wrong(got: &Value, want: &Value) -> String {
    format!("got {}, expected {}", short(got), short(want))
}

fn equal(got: &Value, want: &Value) -> Scored {
    if same(got, want) {
        (1.0, None)
    } else {
        (0.0, Some(wrong(got, want)))
    }
}

fn similar(got: &Value, want: &Value) -> Scored {
    let plain = |value: &Value| -> Vec<char> {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_lowercase);
        let words: Vec<&str> = text.split_whitespace().collect();
        words.join(" ").chars().take(LONGEST).collect()
    };
    if got.is_null() {
        return (0.0, Some(wrong(got, want)));
    }
    let (a, b) = (plain(got), plain(want));
    let longest = a.len().max(b.len());
    if longest == 0 {
        return (1.0, None);
    }
    let score = 1.0 - ratio(changes(&a, &b), longest);
    (score, (score < 1.0).then(|| wrong(got, want)))
}

/// The fewest characters to add, drop or replace that turn `a` into `b`.
fn changes(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, from) in a.iter().enumerate() {
        let mut before = i;
        row[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let replaced = before + usize::from(from != to);
            before = row[j + 1];
            row[j + 1] = replaced.min(before + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

fn fields(got: &Value, want: &Value) -> Scored {
    let Some(wanted) = want.as_object().filter(|all| !all.is_empty()) else {
        return equal(got, want);
    };
    let missed: Vec<String> = wanted
        .iter()
        .filter(|(name, value)| !same(got.get(name.as_str()).unwrap_or(&Value::Null), value))
        .map(|(name, value)| {
            let found = got.get(name.as_str()).unwrap_or(&Value::Null);
            format!("{name}: got {}, expected {}", short(found), short(value))
        })
        .collect();
    let score = 1.0 - ratio(missed.len(), wanted.len());
    (score, (!missed.is_empty()).then(|| missed.join("; ")))
}

/// The tools in both lists, of all that are in one of them: a tool that was missed and one that was
/// not asked for both count against. A call is its name, or an object that has it under `tool` or
/// `name`.
fn called(got: &Value, want: &Value) -> Scored {
    let names = |value: &Value| -> BTreeSet<String> {
        let name = |call: &Value| {
            let named = call.get("tool").or_else(|| call.get("name"));
            named.unwrap_or(call).as_str().map(str::to_owned)
        };
        let calls = value.as_array().map_or(&[][..], Vec::as_slice);
        calls.iter().filter_map(name).collect()
    };
    let (got, want) = (names(got), names(want));
    let all = got.union(&want).count();
    if got == want {
        return (1.0, None);
    }
    let score = ratio(got.intersection(&want).count(), all);
    (score, Some(wrong(&json!(got), &json!(want))))
}

/// What a scoring node answered.
pub(crate) fn given(answer: &Value) -> Result<Scored, String> {
    let score = answer.get("score").and_then(Value::as_f64);
    let Some(score) = score.filter(|score| (0.0..=1.0).contains(score)) else {
        return Err(format!(
            "it must answer {{ \"score\": 0..1, \"why\"?: \"..\" }}, not {}",
            short(answer)
        ));
    };
    let why = answer.get("why").and_then(Value::as_str);
    Ok((score, why.map(str::to_owned)))
}

#[allow(clippy::cast_precision_loss)] // counts of characters and fields
pub(crate) fn ratio(part: usize, of: usize) -> f64 {
    part as f64 / of as f64
}

/// A value as one short line of a report.
pub(crate) fn short(value: &Value) -> String {
    let text = value.to_string();
    let mut out: String = text.chars().take(120).collect();
    if out.len() < text.len() {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)] // written in place
    fn score(metric: Value, output: Value, expected: Value) -> Option<f64> {
        let metric: Metric = serde_json::from_value(metric).unwrap();
        assert_eq!(metric.problem(), None);
        let scored = metric.score(&output, &expected)?;
        Some((scored.0 * 1000.0).round() / 1000.0)
    }

    #[test]
    fn each_metric_reads_its_place_and_scores_from_zero_to_one() {
        let equal = json!({ "equal": "a.0.label" });
        let of = |label: Value| json!({ "a": [{ "label": label }] });
        assert_eq!(
            score(equal.clone(), of(json!("x")), of(json!("x"))),
            Some(1.0)
        );
        assert_eq!(
            score(equal.clone(), of(json!(1.0)), of(json!(1))),
            Some(1.0)
        );
        assert_eq!(score(equal.clone(), json!({}), of(json!("x"))), Some(0.0));
        assert_eq!(score(equal, of(json!("x")), json!({})), None);
        // An answer with more than what was expected is not equal.
        let whole = json!({ "equal": "" });
        assert_eq!(
            score(whole, json!({ "a": 1, "b": 2 }), json!({ "a": 1 })),
            Some(0.0)
        );
        let elsewhere = json!({ "equal": "label", "expected": "team" });
        assert_eq!(
            score(elsewhere, json!({ "label": "x" }), json!({ "team": "x" })),
            Some(1.0)
        );
    }

    #[test]
    fn texts_are_compared_by_what_would_change() {
        let similar = |a: &str, b: &str| {
            score(
                json!({ "similar": "t" }),
                json!({ "t": a }),
                json!({ "t": b }),
            )
            .unwrap()
        };
        assert!((similar("Open  until SIX.", "open until six.") - 1.0).abs() < 1e-9);
        assert!((similar("kitten", "sitting") - 0.571).abs() < 1e-9);
        assert!((similar("", "abc")).abs() < 1e-9);
        assert!((similar("", "") - 1.0).abs() < 1e-9);
        let none = score(json!({ "similar": "t" }), json!({}), json!({ "t": "null" }));
        assert_eq!(none, Some(0.0));
    }

    #[test]
    fn fields_and_tools_give_part_of_the_score() {
        let want = json!({ "order": { "id": "A1", "cents": 990, "note": null } });
        let got = json!({ "order": { "id": "A1", "cents": 99 } });
        assert_eq!(score(json!({ "fields": "order" }), got, want), Some(0.667));
        let calls =
            json!({ "calls": [{ "tool": "orders_find", "input": {} }, { "name": "refund" }] });
        let tools = json!({ "called": "calls" });
        let one = json!({ "calls": ["orders_find"] });
        assert_eq!(score(tools.clone(), calls, one.clone()), Some(0.5));
        assert_eq!(score(tools.clone(), json!({}), one), Some(0.0));
        let none = json!({ "calls": [] });
        assert_eq!(score(tools, none.clone(), none), Some(1.0));
    }

    #[test]
    fn a_node_must_answer_a_score() {
        assert_eq!(
            given(&json!({ "score": 0.5, "why": "half" })),
            Ok((0.5, Some("half".to_owned())))
        );
        assert!(given(&json!({ "score": 7 })).is_err());
        assert!(given(&json!({ "text": "good" })).is_err());
        let both: Metric =
            serde_json::from_value(json!({ "node": "a/b@1", "expected": "x" })).unwrap();
        assert!(both.problem().is_some());
        let min: Metric = serde_json::from_value(json!({ "equal": "x", "min": 80 })).unwrap();
        assert!(min.problem().is_some());
    }
}
