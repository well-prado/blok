//! Credential redaction, at two points.
//!
//! Before storage (`open_run_input`): a run header keeps the trigger input so `resume_run` can
//! replay it. Credential headers and cookies land there only when the workflow reads them (an
//! OIDC callback compares `${request.cookies.state}`), and only until the run ends: the
//! authenticated `Principal` is stored on its own, and secrets reach nodes through `connections`.
//! A header the project names in `blok.json` `"neverStore"` never lands there (`blank_headers`).
//!
//! Before people and tools read (`Redactor`, ADR 0030): the Studio run API and the logs hide
//! sensitive keys at any depth. The journal keeps the real values while a run can still resume
//! (a retry or a crash replays its input); once it has ended, what it stored loses them too
//! (`Redactor::finished_input`, `forget.rs`, ADR 0030 addenda), and such a run cannot be replayed.

use std::borrow::Cow;
use std::sync::Arc;

use serde_json::Value;

use crate::forget::holds_placeholder;
use crate::ports::Logger;
use crate::telling::NodeLine;

/// What stands for a value of the journal sealed under a key this process was not given, where it
/// shows runs and holds none (`blokctl studio serve --tickets`).
pub const SEALED_VALUE: &str = "[SEALED]";

/// What a value over 1 MB reads as in a process that shows the databases of many (BLOK-598); the
/// driver writes it (`crates/vendor/sqlx-postgres/src/connection/answer.rs`).
pub const TOO_LARGE_VALUE: &str = "[TOO LARGE]";

/// Value persisted in place of a redacted credential.
pub const REDACTED: &str = "[REDACTED]";

/// Keys whose values observers never see, on top of a project's `blok.json` `"redact"` list.
pub const DEFAULT_REDACT_KEYS: &[&str] = &[
    "password",
    "secret",
    "token",
    "accessToken",
    "refreshToken",
    "apiKey",
    "authorization",
    "cardNumber",
    "pan",
    "cvv",
    "cvc",
    // `${request.rawBody}` holds the body's fields as text, `password` included.
    "rawBody",
    "rawBase64",
    // And `${request.rawQuery}` the query's, a `token` included.
    "rawQuery",
    // The session a route hands out, in the `$http` answer its run stores.
    "setCookie",
];

/// Names of five letters or more also match as a suffix (`clientSecret`, `x-api-key`); shorter
/// ones (`pan`, `cvv`) only whole, so `span` or `company` stay visible.
const SUFFIX_MIN_LEN: usize = 5;

/// Hides sensitive values from what people and tools read. A key matches a name when they are
/// equal ignoring case, `_` and `-` (`refresh_token` is `refreshToken`), or when it ends with a
/// name of five letters or more (`newPassword`, `clientSecret`).
#[derive(Debug, Clone)]
pub struct Redactor {
    names: Vec<String>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new(std::iter::empty::<&str>())
    }
}

impl Redactor {
    /// [`DEFAULT_REDACT_KEYS`] plus `extra`.
    pub fn new<I, S>(extra: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let names = DEFAULT_REDACT_KEYS.iter().map(|name| normalize(name));
        let names = names.collect();
        Self { names }.also(extra)
    }

    /// This redactor, which hides `extra` too.
    #[must_use]
    pub fn also<I, S>(&self, extra: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let extra = extra.into_iter().map(|name| normalize(name.as_ref()));
        let mut names = self.names.clone();
        names.extend(extra.filter(|name| !name.is_empty()));
        names.sort_unstable();
        names.dedup();
        Self { names }
    }

    /// True when the value under `key` is hidden.
    pub fn hides(&self, key: &str) -> bool {
        let key = normalize(key);
        self.names.iter().any(|name| {
            key == *name || (name.len() >= SUFFIX_MIN_LEN && key.ends_with(name.as_str()))
        })
    }

    /// A copy of `value` with every hidden key's value, at any depth, set to [`REDACTED`].
    pub fn value(&self, value: &Value) -> Value {
        let mut copy = value.clone();
        self.redact(&mut copy);
        copy
    }

    /// Whether [`Redactor::value`] would change `value`.
    pub fn finds(&self, value: &Value) -> bool {
        match value {
            Value::Object(map) => map.iter().any(|(key, inner)| match inner {
                Value::Null => false,
                Value::String(text) if text == REDACTED => false,
                _ => self.hides(key) || self.finds(inner),
            }),
            Value::Array(items) => items.iter().any(|item| self.finds(item)),
            _ => false,
        }
    }

    /// Redacts `value` where it is. A `null` stays `null`: it hides nothing.
    pub fn redact(&self, value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map.iter_mut() {
                    if !self.hides(key) {
                        self.redact(inner);
                    } else if !inner.is_null() {
                        *inner = Value::String(REDACTED.to_owned());
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.redact(item)),
            _ => {}
        }
    }

    /// What a run that has ended keeps of its stored input (ADR 0030, addendum): a copy with
    /// every hidden key's value replaced, or `None` when it hides nothing (most runs).
    /// Credential headers and cookies go too, whether or not the open run kept them.
    pub fn finished_input(&self, stored: &Value) -> Option<Value> {
        let mut copy = redact_run_input(stored);
        self.redact(&mut copy);
        (copy != *stored).then_some(copy)
    }

    /// A log line with the JSON it ends with redacted (`login input: {"password":..}`); a line
    /// without JSON comes back as it is.
    pub fn message<'a>(&self, message: &'a str) -> Cow<'a, str> {
        let Some(start) = message.find(['{', '[']) else {
            return Cow::Borrowed(message);
        };
        let Ok(mut json) = serde_json::from_str::<Value>(&message[start..]) else {
            return Cow::Borrowed(message);
        };
        if !self.finds(&json) {
            return Cow::Borrowed(message);
        }
        self.redact(&mut json);
        Cow::Owned(format!("{}{json}", &message[..start]))
    }
}

fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '_' && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A logger whose lines go through a [`Redactor`] first. The engine wraps its own logger in one,
/// so handlers' lines are covered too.
pub(crate) struct RedactingLogger {
    inner: Arc<dyn Logger>,
    redactor: Arc<Redactor>,
}

impl RedactingLogger {
    pub(crate) fn new(inner: Arc<dyn Logger>, redactor: Arc<Redactor>) -> Self {
        Self { inner, redactor }
    }
}

impl std::fmt::Debug for RedactingLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedactingLogger")
            .field("redactor", &self.redactor)
            .finish_non_exhaustive()
    }
}

impl Logger for RedactingLogger {
    fn info(&self, message: &str) {
        self.inner.info(&self.redactor.message(message));
    }

    fn error(&self, message: &str) {
        self.inner.error(&self.redactor.message(message));
    }

    fn line(&self, mut line: NodeLine) -> Option<NodeLine> {
        if let Cow::Owned(message) = self.redactor.message(&line.message) {
            line.message = message;
        }
        for (key, value) in &mut line.fields {
            if !self.redactor.hides(key) {
                self.redactor.redact(value);
            } else if !value.is_null() {
                *value = Value::String(REDACTED.to_owned());
            }
        }
        self.inner.line(line)
    }
}

/// Header-name fragments that mark a credential (matched case-insensitively).
const SENSITIVE_HEADER_FRAGMENTS: &[&str] = &[
    "authorization",
    "cookie",
    "api-key",
    "apikey",
    "token",
    "secret",
    "password",
    "session",
];

/// Returns a copy of `input` that is safe to keep once its run has ended: every credential-bearing
/// header under `headers` and every value under `cookies` is replaced by [`REDACTED`]. Everything
/// else is kept verbatim.
pub fn redact_run_input(input: &Value) -> Value {
    open_run_input(input, false, false)
}

/// What a run header stores while its run is open, so a retry or a resume replays it (ADR 0030
/// addendum): the input as given, with credential headers and cookies kept only when the
/// workflow reads them (`keep_headers`, `keep_cookies`), [`REDACTED`] otherwise.
pub fn open_run_input(input: &Value, keep_headers: bool, keep_cookies: bool) -> Value {
    let mut out = input.clone();
    let Value::Object(map) = &mut out else {
        return out;
    };
    if !keep_headers && let Some(Value::Object(headers)) = map.get_mut("headers") {
        for (name, value) in headers.iter_mut() {
            if is_sensitive_header(name) {
                *value = Value::String(REDACTED.to_owned());
            }
        }
    }
    if !keep_cookies && let Some(Value::Object(cookies)) = map.get_mut("cookies") {
        for value in cookies.values_mut() {
            *value = Value::String(REDACTED.to_owned());
        }
    }
    out
}

/// Blanks the headers named in `names` (any case), and every cookie when `cookie` is one of them:
/// what a project says no run may store (`blok.json` `"neverStore"`), whatever its workflow reads.
pub(crate) fn blank_headers(input: &mut Value, names: &[String]) {
    let listed = |header: &str| names.iter().any(|name| name.eq_ignore_ascii_case(header));
    for (part, all) in [("headers", false), ("cookies", listed("cookie"))] {
        if let Some(Value::Object(values)) = input.get_mut(part) {
            for (name, value) in values.iter_mut() {
                if all || (part == "headers" && listed(name)) {
                    *value = Value::String(REDACTED.to_owned());
                }
            }
        }
    }
}

/// True when a stored run input lost values to [`Redactor::finished_input`]: a value outside
/// `headers` and `cookies` (always redacted) reads [`REDACTED`]. Such a run cannot be replayed.
pub fn input_lost_secrets(input: &Value) -> bool {
    match input {
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| key != "headers" && key != "cookies" && holds_placeholder(value)),
        other => holds_placeholder(other),
    }
}

/// True when a header with this name carries a credential (`Authorization`, `Cookie`,
/// `X-Api-Key`, `X-Auth-Token`, `X-Session-Id`, ...).
pub fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_HEADER_FRAGMENTS
        .iter()
        .any(|fragment| lower.contains(fragment))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{REDACTED, Redactor, input_lost_secrets, redact_run_input};

    #[test]
    fn a_stored_answer_hides_its_cookie_and_finds_says_so() {
        let redactor = Redactor::default();
        let answer = |cookie: serde_json::Value| json!({ "$http": { "headers": { "set-cookie": cookie }, "body": 1 } });
        let stored = answer(json!(["sid=abc; HttpOnly"]));
        assert!(redactor.finds(&stored));
        let hidden = redactor.value(&stored);
        assert_eq!(hidden, answer(json!(REDACTED)));
        assert!(!redactor.finds(&hidden), "nothing is left to hide");
        assert!(!redactor.finds(&json!({ "password": null, "a": [{ "b": 1 }] })));
    }

    #[test]
    fn an_ended_runs_input_loses_its_secrets_and_says_so() {
        let redactor = Redactor::new(["cpf"]);
        let stored = redact_run_input(&json!({
            "body": { "email": "a@b.dev", "password": "pw", "payer": { "cpf": "123" } },
            "query": { "token": "t" },
            "headers": { "authorization": "Bearer x", "accept": "*/*" }
        }));
        assert!(!input_lost_secrets(&stored), "headers alone do not count");
        let ended = redactor.finished_input(&stored).unwrap_or_default();
        assert_eq!(ended["body"]["password"], REDACTED);
        assert_eq!(ended["body"]["payer"]["cpf"], REDACTED);
        assert_eq!(ended["query"]["token"], REDACTED);
        assert_eq!(ended["body"]["email"], "a@b.dev");
        assert!(input_lost_secrets(&ended));
        // Nothing to hide: nothing to write.
        assert_eq!(
            redactor.finished_input(&json!({ "body": { "sku": "a" } })),
            None
        );
    }

    #[test]
    fn hides_listed_keys_at_any_depth_whatever_their_case() {
        let redactor = Redactor::new(["iban"]);
        let input = json!({
            "body": {
                "email": "a@b.dev",
                "Password": "pw-pw-pw-pw",
                "card": { "CARD_NUMBER": "4242424242424242", "cvc": "123", "expMonth": 12 },
                "items": [{ "sku": "a", "refresh_token": "rt_1" }, { "apiKey": { "k": 1 } }],
                "IBAN": "DE00",
                "newPassword": "x",
                "x-api-key": "sk",
                "clientSecret": "cs-cs",
                "span": "kept",
                "company": "kept",
                "token": null
            }
        });
        let out = redactor.value(&input);
        let body = &out["body"];
        for hidden in [
            &body["Password"],
            &body["card"]["CARD_NUMBER"],
            &body["card"]["cvc"],
            &body["items"][0]["refresh_token"],
            &body["items"][1]["apiKey"],
            &body["IBAN"],
            &body["newPassword"],
            &body["x-api-key"],
            &body["clientSecret"],
        ] {
            assert_eq!(hidden, REDACTED);
        }
        assert_eq!(body["email"], "a@b.dev");
        assert_eq!(body["card"]["expMonth"], 12);
        assert_eq!(body["items"][0]["sku"], "a");
        assert_eq!(
            (&body["span"], &body["company"]),
            (&json!("kept"), &json!("kept"))
        );
        assert!(body["token"].is_null());
        assert!(!out.to_string().contains("pw-pw-pw-pw"));
    }

    #[test]
    fn log_lines_lose_the_secrets_of_the_json_they_carry() {
        let redactor = Redactor::default();
        let line = r#"login input: {"email":"a@b.dev","password":"pw-pw-pw-pw"}"#;
        let out = redactor.message(line);
        assert!(!out.contains("pw-pw-pw-pw"), "{out}");
        assert!(
            out.starts_with("login input: {") && out.contains("a@b.dev"),
            "{out}"
        );
        assert_eq!(
            redactor.message("run r1 lost its lease"),
            "run r1 lost its lease"
        );
        assert_eq!(redactor.message("odd { not json"), "odd { not json");
    }

    #[test]
    fn redacts_credential_headers_and_every_cookie() {
        let input = json!({
            "method": "POST",
            "body": { "email": "a@b.dev" },
            "headers": {
                "authorization": "Bearer eyJ.secret",
                "Proxy-Authorization": "Basic abc",
                "cookie": "sid=s3cr3t",
                "x-api-key": "sk_live_1",
                "x-auth-token": "tok",
                "accept": "application/json",
                "x-request-id": "req_1"
            },
            "cookies": { "sid": "s3cr3t", "theme": "dark" }
        });
        let out = redact_run_input(&input);
        for name in [
            "authorization",
            "Proxy-Authorization",
            "cookie",
            "x-api-key",
            "x-auth-token",
        ] {
            assert_eq!(out["headers"][name], REDACTED, "{name} was kept");
        }
        assert_eq!(out["headers"]["accept"], "application/json");
        assert_eq!(out["headers"]["x-request-id"], "req_1");
        assert_eq!(out["cookies"]["sid"], REDACTED);
        assert_eq!(out["cookies"]["theme"], REDACTED);
        assert_eq!(out["body"], input["body"]);
        assert_eq!(out["method"], "POST");
    }

    #[test]
    fn leaves_payloads_without_headers_untouched() {
        let input = json!({ "body": { "authorization": "not a header" } });
        assert_eq!(redact_run_input(&input), input);
        assert_eq!(redact_run_input(&json!(42)), json!(42));
    }
}
