//! The keys of a JSON workflow no part of BLOK reads (BLOK-413).
//!
//! `ratelimit` for `rateLimit` used to load as if it were not there, and the route went out with
//! no limit. The keys come from the v1 schema of a workflow, the one an editor underlines with,
//! so the two never disagree.

use std::fmt;
use std::sync::LazyLock;

use serde_json::{Map, Value};

static SCHEMA: LazyLock<Value> = LazyLock::new(crate::schemas::workflow_v1);

/// A key a workflow file has where BLOK has none by that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKey {
    /// Where the object with the key is (`trigger.http`, `steps[0]`); empty at the top.
    pub at: String,
    pub key: String,
    /// The key it was likely meant to be.
    pub meant: Option<String>,
    /// Every key the object may have.
    pub known: Vec<String>,
}

impl fmt::Display for UnknownKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { at, key, .. } = self;
        if at.is_empty() {
            write!(f, "the workflow has no key \"{key}\". ")?;
        } else {
            write!(f, "{at} has no key \"{key}\". ")?;
        }
        match &self.meant {
            Some(meant) => write!(f, "Did you mean \"{meant}\"?"),
            None => write!(f, "It takes: {}.", self.known.join(", ")),
        }
    }
}

/// Every key of a workflow file that BLOK does not know. What an app writes
/// freely (inputs, `result`, the schemas of a body or an output) is never looked at.
pub fn unknown_keys(workflow: &Value) -> Vec<UnknownKey> {
    let mut found = Vec::new();
    walk(&SCHEMA, workflow, "", &mut found);
    found
}

fn walk(schema: &Value, value: &Value, at: &str, found: &mut Vec<UnknownKey>) {
    if let Some(target) = schema.get("$ref").and_then(Value::as_str) {
        if let Some(def) = SCHEMA.pointer(target.trim_start_matches('#')) {
            walk(def, value, at, found);
        }
        return;
    }
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        found.extend(closest(any, value, at));
        return;
    }
    match value {
        Value::Object(fields) => walk_object(schema, fields, at, found),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for (i, item) in items.iter().enumerate() {
                    walk(item_schema, item, &format!("{at}[{i}]"), found);
                }
            }
        }
        _ => {}
    }
}

fn walk_object(schema: &Value, fields: &Map<String, Value>, at: &str, found: &mut Vec<UnknownKey>) {
    let props = schema.get("properties").and_then(Value::as_object);
    let extra = schema.get("additionalProperties");
    for (key, value) in fields {
        let here = if at.is_empty() {
            key.clone()
        } else {
            format!("{at}.{key}")
        };
        if let Some(prop) = props.and_then(|p| p.get(key)) {
            walk(prop, value, &here, found);
        } else if extra == Some(&Value::Bool(false)) {
            let known: Vec<String> = props.into_iter().flat_map(Map::keys).cloned().collect();
            let unused = known.iter().filter(|k| !fields.contains_key(*k));
            found.push(UnknownKey {
                at: at.to_owned(),
                key: key.clone(),
                meant: nearest(key, unused),
                known,
            });
        } else if let Some(each) = extra {
            walk(each, value, &here, found);
        }
    }
}

/// The unknown keys under the alternative the value was most likely meant to be: one whose
/// required keys are all there, else the one that leaves the fewest keys unexplained.
fn closest(alternatives: &[Value], value: &Value, at: &str) -> Vec<UnknownKey> {
    let read = alternatives.iter().filter_map(|alternative| {
        let schema = resolved(alternative);
        let object = schema.get("type").and_then(Value::as_str) == Some("object");
        if object != value.is_object() {
            return None;
        }
        let required = schema.get("required").and_then(Value::as_array);
        let missing = required
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|key| value.get(key).is_none());
        let mut found = Vec::new();
        walk(schema, value, at, &mut found);
        let own = found.iter().filter(|k| k.at == at);
        let unexplained = own.clone().filter(|k| k.meant.is_none()).count();
        Some(((missing, unexplained, own.count()), found))
    });
    let best = read.min_by_key(|(score, _)| *score);
    best.map(|(_, found)| found).unwrap_or_default()
}

fn resolved(schema: &Value) -> &Value {
    let target = schema.get("$ref").and_then(Value::as_str);
    target
        .and_then(|t| SCHEMA.pointer(t.trim_start_matches('#')))
        .unwrap_or(schema)
}

/// The known key a typing mistake away from `key`, letter case, `-` and `_` aside.
#[must_use]
pub fn nearest<'a>(key: &str, known: impl Iterator<Item = &'a String>) -> Option<String> {
    let plain = |s: &str| -> Vec<char> {
        let letters = s.chars().filter(|c| !matches!(c, '-' | '_'));
        letters.flat_map(char::to_lowercase).collect()
    };
    let written = plain(key);
    let most = (written.len() / 3).clamp(1, 3);
    known
        .map(|k| (distance(&written, &plain(k)), k))
        .filter(|(d, k)| *d <= most && *d < k.len())
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k.clone())
}

/// Letters to add, drop, change or swap with the next one to turn `a` into `b`.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut before: Vec<usize> = Vec::new();
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, y) in b.iter().enumerate() {
            let changed = last[j] + usize::from(x != y);
            let mut best = changed.min(last[j + 1] + 1).min(row[j] + 1);
            if i > 0 && j > 0 && *x == b[j - 1] && a[i - 1] == *y {
                best = best.min(before[j - 1] + 1);
            }
            row.push(best);
        }
        before = std::mem::replace(&mut last, row);
    }
    last.last().copied().unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(workflow: &Value) -> Vec<String> {
        let found = unknown_keys(workflow);
        found.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_misspelled_key_is_named_with_the_one_it_was_meant_to_be() {
        let wf = json!({
            "name": "pay",
            "trigger": { "http": { "method": "POST", "path": "/pay", "ratelimit": { "limit": 1, "per": "1h" } } },
            "steps": [
                { "name": "charge", "node": "a/b@1", "retires": 2, "onErorr": [] },
                { "name": "wait", "wait": { "event": "paid", "timeuot": "1h" } }
            ],
            "reponse": { "headers": {} }
        });
        let mut out = said(&wf);
        out.sort();
        assert_eq!(
            out,
            [
                "steps[0] has no key \"onErorr\". Did you mean \"onError\"?",
                "steps[0] has no key \"retires\". Did you mean \"retries\"?",
                "steps[1].wait has no key \"timeuot\". Did you mean \"timeout\"?",
                "the workflow has no key \"reponse\". Did you mean \"response\"?",
                "trigger.http has no key \"ratelimit\". Did you mean \"rateLimit\"?",
            ]
        );
    }

    #[test]
    fn a_key_like_no_other_gets_the_list_of_those_that_exist() {
        let wf =
            json!({ "name": "x", "steps": [{ "name": "a", "node": "a/b@1", "timeout": "5s" }] });
        let out = said(&wf);
        assert!(out[0].starts_with("steps[0] has no key \"timeout\". It takes: "));
        assert!(out[0].contains("deadline"), "{out:?}");
    }

    #[test]
    fn nested_entries_are_read_and_a_misspelled_required_key_is_told() {
        let wf = json!({ "name": "x", "steps": [
            { "conditions": [
                { "if": "${request.body.a}", "steps": [{ "name": "a", "nod": "a/b@1" }] },
                { "else": [{ "parallel": [{ "name": "c", "node": "a/b@1", "undoo": [] }] }] }
            ] },
            { "fail": "nope", "mesage": "no" },
            { "transaction": "t", "steps": [{ "name": "d", "node": "a/b@1", "conect": {} }] }
        ] });
        let found = unknown_keys(&wf);
        let at: Vec<_> = found
            .iter()
            .map(|k| (k.at.as_str(), k.meant.as_deref().unwrap()))
            .collect();
        assert_eq!(
            at,
            [
                ("steps[0].conditions[0].steps[0]", "node"),
                ("steps[0].conditions[1].else[0].parallel[0]", "undo"),
                ("steps[1]", "message"),
                ("steps[2].steps[0]", "connect"),
            ]
        );
    }

    #[test]
    fn an_entry_that_is_two_things_at_once_is_refused() {
        let wf = json!({ "name": "x", "steps": [{ "name": "a", "node": "a/b@1", "fail": "no" }] });
        assert_eq!(unknown_keys(&wf)[0].key, "fail");
    }

    #[test]
    fn what_an_app_writes_freely_is_left_alone() {
        let any = json!({ "anything": { "ratelimit": 1 } });
        let wf = json!({
            "$schema": "x", "name": "x",
            "trigger": {
                "http": { "method": "GET", "path": "/", "body": any, "query": any, "errors": { "mine": 409 },
                    "auth": { "mode": "required", "verify": "keys/verify@1" } },
                "cron": { "schedule": "@daily", "body": any }
            },
            "steps": [{ "name": "a", "node": "a/b@1", "inputs": any, "output": any, "connect": { "db": "main" } }],
            "result": any
        });
        assert_eq!(unknown_keys(&wf), []);
    }
}
