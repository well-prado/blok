//! What an app keeps of its steps' values for whoever looks at a run later (BLOK-434, ADR 0073):
//! each step's input, output and error text, beside its span. Never what the run needs to go on
//! (the journal has that), and never a secret: a value is hidden by its key, as everywhere (ADR
//! 0030), and also by what it is. A session cookie, a header of `neverStore` or a token an earlier
//! step returned stays hidden when a later step takes it under a name that tells nothing.

use std::collections::BTreeSet;
use std::sync::Arc;

use blok_domain::BlokError;
use blok_domain::error::CODE_WORKFLOW_SUSPENDED;
use blok_domain::never_store::json_bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::Given;
use crate::redact::{REDACTED, Redactor, blank_headers, redact_run_input};

/// Largest value kept, and the most one execution of a run keeps, in bytes of text.
const MAX_VALUE: usize = 64 * 1024;
const MAX_RUN: usize = 1024 * 1024;

/// From this length a secret is also looked for inside longer texts (`Bearer <token>`); a
/// shorter one (a card's `cvv`) only as the whole value, or half of every text would go.
const INSIDE_FROM: usize = 6;

/// Which runs keep their steps' values (`blok.json` `observability.keepValues`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeepValues {
    #[default]
    None,
    /// Only an execution that failed.
    Failures,
    All,
}

impl KeepValues {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Failures => "failures",
            Self::All => "all",
        }
    }
}

/// What was kept of one call.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepValues {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// The text of the error it ended with; its code is the span's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// A value was over the limit, and so is not here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub too_large: bool,
    /// The sizes of values of `neverStore`, kept in their place (ADR 0083).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_stored: Option<ValueSizes>,
    /// Its node was not called: a try took the output from elsewhere (BLOK-444).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<Given>,
}

/// How many bytes a call's values had as JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ValueSizes {
    pub input: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

impl StepValues {
    pub(crate) fn of_size(input: &Value) -> Self {
        let sizes = ValueSizes {
            input: json_bytes(input),
            output: None,
        };
        Self {
            not_stored: Some(sizes),
            ..Self::default()
        }
    }
}

/// How an engine keeps values.
#[derive(Debug, Clone)]
pub(crate) struct Keeping {
    pub(crate) mode: KeepValues,
    pub(crate) redactor: Arc<Redactor>,
    pub(crate) never_store: Arc<[String]>,
}

/// The values of one execution of a run, gathered while it goes.
#[derive(Debug)]
pub(crate) struct Gathered {
    keeping: Keeping,
    secrets: Secrets,
    room: usize,
}

impl Gathered {
    pub(crate) fn new(keeping: &Keeping) -> Option<Self> {
        (keeping.mode != KeepValues::None).then(|| Self {
            keeping: keeping.clone(),
            secrets: Secrets::default(),
            room: MAX_RUN,
        })
    }

    /// Learns the secrets of a value the run read without keeping it (a signal's payload).
    pub(crate) fn learn(&mut self, value: &Value) {
        self.secrets.under_keys(value, &self.keeping.redactor);
    }

    /// A run's own request, its credentials gone.
    pub(crate) fn hide(&self, text: &str) -> String {
        let mut text = text.to_owned();
        self.secrets.scrub_text(&mut text);
        text
    }

    pub(crate) fn request(&mut self, input: &Value) -> StepValues {
        let mut shown = redact_run_input(input);
        blank_headers(&mut shown, &self.keeping.never_store);
        self.secrets.gone(input, &shown);
        let mut kept = StepValues::default();
        kept.input = self.take(&shown, &mut kept.too_large);
        kept
    }

    pub(crate) fn input(&mut self, input: &Value) -> StepValues {
        let mut kept = StepValues::default();
        kept.input = self.take(input, &mut kept.too_large);
        kept
    }

    pub(crate) fn ended(&mut self, kept: &mut StepValues, ended: Result<&Value, &BlokError>) {
        match ended {
            Ok(output) => kept.output = self.take(output, &mut kept.too_large),
            Err(err) if err.code == CODE_WORKFLOW_SUSPENDED => {}
            Err(err) => {
                let text = Value::String(err.message.clone());
                if let Some(Value::String(text)) = self.take(&text, &mut kept.too_large) {
                    kept.message = Some(text);
                }
            }
        }
    }

    fn take(&mut self, value: &Value, too_large: &mut bool) -> Option<Value> {
        self.secrets.under_keys(value, &self.keeping.redactor);
        let Some(size) = size_within(value, self.room.min(MAX_VALUE)) else {
            *too_large = true;
            return None;
        };
        self.room -= size;
        Some(self.keeping.redactor.value(value))
    }

    /// Whether an execution that ended like this keeps its values.
    pub(crate) fn wants(&self, error_code: Option<&str>) -> bool {
        match self.keeping.mode {
            KeepValues::None => false,
            KeepValues::Failures => error_code.is_some_and(|code| code != CODE_WORKFLOW_SUSPENDED),
            KeepValues::All => true,
        }
    }

    /// Hides in `values` every secret the whole execution met, whatever the key it is under.
    pub(crate) fn scrub(&self, values: &mut StepValues) {
        for value in [&mut values.input, &mut values.output]
            .into_iter()
            .flatten()
        {
            self.secrets.scrub(value);
        }
        if let Some(text) = &mut values.message {
            self.secrets.scrub_text(text);
        }
    }
}

/// The bytes of `value` as text, near enough, or `None` past `limit`; it stops there, so a huge
/// value costs no more than the limit.
fn size_within(value: &Value, limit: usize) -> Option<usize> {
    let mut left = limit;
    spend(value, &mut left).then(|| limit - left)
}

fn spend(value: &Value, left: &mut usize) -> bool {
    let own = match value {
        Value::String(text) => text.len() + 2,
        Value::Null | Value::Bool(_) | Value::Number(_) => 8,
        Value::Array(items) => items.len() + 2,
        Value::Object(map) => map.keys().map(|key| key.len() + 4).sum::<usize>() + 2,
    };
    let Some(rest) = left.checked_sub(own) else {
        return false;
    };
    *left = rest;
    match value {
        Value::Array(items) => items.iter().all(|item| spend(item, left)),
        Value::Object(map) => map.values().all(|item| spend(item, left)),
        _ => true,
    }
}

/// The secrets an execution met, by their own text.
#[derive(Debug, Default)]
struct Secrets(BTreeSet<String>);

impl Secrets {
    /// What the redactor hides in `value`.
    fn under_keys(&mut self, value: &Value, redactor: &Redactor) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    if redactor.hides(key) {
                        self.all_in(inner);
                    } else {
                        self.under_keys(inner, redactor);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.under_keys(item, redactor);
                }
            }
            _ => {}
        }
    }

    /// What `after` lost of `before`: the credentials of a request. A short cookie (`theme`) is
    /// hidden there but is no secret elsewhere.
    fn gone(&mut self, before: &Value, after: &Value) {
        match (before, after) {
            (Value::Object(before), Value::Object(after)) => {
                for (key, value) in before {
                    self.gone(value, after.get(key).unwrap_or(&Value::Null));
                }
            }
            (Value::String(text), Value::String(shown)) if shown == REDACTED => {
                // `Bearer <token>`: a step is given the token alone.
                for part in [text.as_str(), text.rsplit(' ').next().unwrap_or_default()] {
                    if part.len() >= INSIDE_FROM {
                        self.add(part);
                    }
                }
            }
            _ => {}
        }
    }

    fn all_in(&mut self, value: &Value) {
        match value {
            Value::String(text) => self.add(text),
            Value::Number(number) => self.add(&number.to_string()),
            Value::Array(items) => items.iter().for_each(|item| self.all_in(item)),
            Value::Object(map) => map.values().for_each(|item| self.all_in(item)),
            Value::Null | Value::Bool(_) => {}
        }
    }

    fn add(&mut self, text: &str) {
        if !text.is_empty() && text != REDACTED {
            self.0.insert(text.to_owned());
        }
    }

    fn scrub(&self, value: &mut Value) {
        match value {
            Value::String(text) => self.scrub_text(text),
            Value::Number(number) if self.0.contains(&number.to_string()) => {
                *value = Value::String(REDACTED.to_owned());
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.scrub(item)),
            Value::Object(map) => map.values_mut().for_each(|item| self.scrub(item)),
            _ => {}
        }
    }

    fn scrub_text(&self, text: &mut String) {
        if self.0.contains(text.as_str()) {
            REDACTED.clone_into(text);
            return;
        }
        // Longest first, so a secret that holds another goes whole.
        let mut inside: Vec<&String> = self.0.iter().filter(|s| found_in(s, text)).collect();
        inside.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        for secret in inside {
            *text = text.replace(secret.as_str(), REDACTED);
        }
    }
}

fn found_in(secret: &str, text: &str) -> bool {
    secret.len() >= INSIDE_FROM && text.contains(secret)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn gathered(mode: KeepValues) -> Gathered {
        Gathered::new(&Keeping {
            mode,
            redactor: Arc::new(Redactor::default()),
            never_store: Arc::from(vec!["x-card".to_owned()]),
        })
        .unwrap()
    }

    #[test]
    fn a_secret_stays_hidden_under_any_name_and_inside_any_text() {
        let mut all = gathered(KeepValues::All);
        let request = json!({
            "headers": { "authorization": "Bearer abc.def.ghi", "x-card": "4242424242424242" },
            "cookies": { "sid": "sess-123456", "theme": "dark" },
            "body": { "password": "hunter22", "cvv": 123, "text": "dark" }
        });
        let mut run = all.request(&request);
        let mut step = all.input(&json!({
            "credential": "abc.def.ghi", "number": "4242424242424242", "who": "sess-123456",
            "sum": 123, "year": 1234, "theme": "dark", "note": "the word is hunter22."
        }));
        let failed = BlokError::invalid_input("sess-123456 is over", "t");
        all.ended(&mut step, Err(&failed));
        all.scrub(&mut run);
        all.scrub(&mut step);
        assert_eq!(
            step.input.unwrap(),
            json!({
                "credential": REDACTED, "number": REDACTED, "who": REDACTED, "sum": REDACTED,
                "year": 1234, "theme": "dark", "note": "the word is [REDACTED]."
            })
        );
        assert_eq!(step.message.unwrap(), "[REDACTED] is over");
        let run = run.input.unwrap().to_string();
        for secret in ["abc.def", "4242", "sess-", "hunter22", "123"] {
            assert!(!run.contains(secret), "{run} shows {secret}");
        }
    }

    #[test]
    fn a_value_over_the_limit_is_left_out_and_its_secrets_are_still_known() {
        let mut all = gathered(KeepValues::All);
        let mut big = all.input(&json!({ "token": "tok-abcdef", "blob": "x".repeat(MAX_VALUE) }));
        assert!(big.too_large && big.input.is_none());
        all.ended(&mut big, Ok(&json!({ "said": "tok-abcdef" })));
        all.scrub(&mut big);
        assert_eq!(big.output, Some(json!({ "said": REDACTED })));
        // Many small ones reach the run's own limit.
        let text = json!("y".repeat(MAX_VALUE - 10));
        let kept = (0..40).filter(|_| all.input(&text).input.is_some()).count();
        assert_eq!(kept, MAX_RUN / (MAX_VALUE - 8));
    }

    #[test]
    fn failures_keep_only_an_execution_that_failed() {
        let failures = gathered(KeepValues::Failures);
        assert!(failures.wants(Some("refused")));
        assert!(!failures.wants(None));
        assert!(!failures.wants(Some(CODE_WORKFLOW_SUSPENDED)));
    }
}
