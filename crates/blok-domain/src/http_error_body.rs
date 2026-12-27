//! `errorBody`: the shape an http route's errors have on the wire (BLOK-276), for an app that keeps
//! the API of another server, whose clients read `{ "error": "Not found" }` and nothing else.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::named_limit::Allowance;

/// The names a template may read.
const NAMES: [&str; 12] = [
    "code",
    "message",
    "status",
    "details",
    "fields",
    "problems",
    "path",
    "timestamp",
    "retryAfter",
    "limit",
    "remaining",
    "reset",
];

/// What an error the host writes looks like: `{ "error": "${message}" }`, and what is different
/// for some codes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorBody {
    /// Absent, an error keeps the shape it has (under blok.json, or BLOK's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// The answer's content type instead of `application/json` (`application/problem+json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Headers the error answers with, each a template as `body` has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub codes: BTreeMap<String, ErrorOfCode>,
}

/// One code's own body and status; what it leaves out is as for any other error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorOfCode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The answer's content type instead of `application/json` (`application/problem+json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Headers only this code answers with, over those of every error.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

/// What an error is really about, when the host answers it with a more general code: the body that
/// is not JSON behind an `invalid_request`, the error of the app's own `auth.verify` node behind an
/// `unauthenticated`. Only `errorBody` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorCause {
    pub code: String,
    pub message: String,
}

/// What the host knows of an error beside its code and message.
#[derive(Debug, Clone, Copy, Default)]
pub struct ErrorFacts<'a> {
    pub cause: Option<&'a ErrorCause>,
    /// The error's own data (`with_details`, `err.details` in a handler).
    pub details: Option<&'a Value>,
    /// The `Retry-After` it answers with.
    pub retry_after: Option<&'a str>,
    /// What a limit of blok.json `rateLimits` said.
    pub allowance: Option<&'a Allowance>,
    /// The path asked for with its query; absent when the host does not know it.
    pub url: Option<&'a str>,
    /// When the error is answered, unix ms.
    pub now_ms: u64,
}

/// An error as it goes out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedError {
    pub status: u16,
    pub body: Value,
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
}

impl RenderedError {
    /// The body as it is written when it is a text whose content type is not JSON: a page
    /// (`text/html`) goes out without the quotes JSON puts around it.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        let kind = self.content_type.as_deref()?.split(';').next()?.trim();
        let kind = kind.to_ascii_lowercase();
        let is_json = kind.ends_with("/json") || kind.ends_with("+json");
        self.body.as_str().filter(|_| !is_json)
    }
}

/// The statuses that send a browser on to the header `location`.
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

/// blok.json `defaults.errorBody`: the shape of every route whose path starts with `prefix`; the
/// longest prefix wins, and a route's own `errorBody` wins over all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorBodyOfPrefix {
    pub prefix: String,
    pub body: Value,
    /// The answer's content type instead of `application/json` (`application/problem+json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Headers the error answers with, each a template as `body` has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub codes: BTreeMap<String, ErrorOfCode>,
}

/// The shape `shapes` give a route at `path`.
#[must_use]
pub fn error_body_for(shapes: &[ErrorBodyOfPrefix], path: &str) -> Option<ErrorBody> {
    shapes
        .iter()
        .filter(|shape| path.starts_with(&shape.prefix))
        .max_by_key(|shape| shape.prefix.len())
        .map(|shape| ErrorBody {
            body: Some(shape.body.clone()),
            content_type: shape.content_type.clone(),
            headers: shape.headers.clone(),
            codes: shape.codes.clone(),
        })
}

impl ErrorBody {
    /// This shape, with what it leaves out taken from `base` (blok.json's under a route's own).
    #[must_use]
    pub fn over(mut self, base: Self) -> Self {
        self.body = self.body.or(base.body);
        self.content_type = self.content_type.or(base.content_type);
        add_headers(&mut self.headers, base.headers);
        for (code, under) in base.codes {
            let own = self.codes.entry(code).or_default();
            own.body = own.body.take().or(under.body);
            own.status = own.status.or(under.status);
            own.content_type = own.content_type.take().or(under.content_type);
            add_headers(&mut own.headers, under.headers);
        }
        self
    }

    /// The host's error `was` (`{ error, message, fields? }`) on the wire. `codes` are looked up by
    /// its cause first.
    #[must_use]
    pub fn render(&self, status: u16, was: &Value, facts: ErrorFacts<'_>) -> RenderedError {
        let general = was["error"].as_str().unwrap_or("unexpected");
        let code = facts.cause.map_or(general, |c| c.code.as_str());
        let of: Vec<&ErrorOfCode> = [code, general]
            .into_iter()
            .filter_map(|code| self.codes.get(code))
            .collect();
        let status = of.iter().find_map(|o| o.status).unwrap_or(status);
        let message = facts
            .cause
            .map_or_else(|| was["message"].clone(), |c| json!(c.message));
        let values = json!({
            "code": code,
            "message": message,
            "status": status,
            "details": facts.details,
            "fields": was["fields"],
            "problems": was["fields"].as_object().map(|f| f.values().collect::<Vec<_>>()),
            "path": facts.url,
            "timestamp": iso(facts.now_ms),
            "retryAfter": facts.retry_after.and_then(|s| s.parse::<u64>().ok()),
            "limit": facts.allowance.map(|a| a.limit),
            "remaining": facts.allowance.map(|a| a.remaining),
            "reset": facts.allowance.map(|a| a.reset_ms),
        });
        let body = of
            .iter()
            .find_map(|o| o.body.as_ref())
            .or(self.body.as_ref());
        let mut headers = BTreeMap::new();
        for own in of.iter().map(|o| &o.headers).chain([&self.headers]) {
            add_headers(&mut headers, own.clone());
        }
        RenderedError {
            status,
            body: body.map_or_else(|| was.clone(), |body| fill(body, &values)),
            content_type: of
                .iter()
                .find_map(|o| o.content_type.clone())
                .or_else(|| self.content_type.clone()),
            headers: headers
                .into_iter()
                .filter_map(|(name, text)| {
                    let value = if is_location(&name) {
                        fill_text(&text, &in_address(&values))
                    } else {
                        fill_text(&text, &values)
                    };
                    Some((name, header_text(&value)?))
                })
                .collect(),
        }
    }

    /// What is wrong with the templates and statuses.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(body) = &self.body {
            unknown_names(body, &mut out);
        }
        header_problems(&self.headers, &mut out);
        for (code, own) in &self.codes {
            header_problems(&own.headers, &mut out);
            if let Some(body) = &own.body {
                unknown_names(body, &mut out);
            }
            let Some(status) = own.status else { continue };
            let goes_on = REDIRECTS.contains(&status);
            if !goes_on && !(400..=599).contains(&status) {
                out.push(format!(
                    "errorBody gives \"{code}\" a status that is not from 400 to 599, nor one that sends a browser on (303)."
                ));
            }
            if goes_on
                && !own
                    .headers
                    .keys()
                    .chain(self.headers.keys())
                    .any(|name| is_location(name))
            {
                out.push(format!(
                    "errorBody gives \"{code}\" the status {status} and no header \"location\" to send the browser to."
                ));
            }
        }
        out
    }
}

fn is_location(name: &str) -> bool {
    name.eq_ignore_ascii_case("location")
}

/// `values` as they go in an address, `/login?returnTo=${path}`: percent-encoded, so none adds a
/// parameter of its own or names another site.
fn in_address(values: &Value) -> Value {
    let encoded = |value: &Value| {
        let text = header_text(value)?;
        let mut out = String::with_capacity(text.len());
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
        Some(out)
    };
    let fields = values.as_object().into_iter().flatten();
    fields
        .map(|(name, value)| (name.clone(), json!(encoded(value))))
        .collect::<Map<_, _>>()
        .into()
}

/// Adds the headers of `under` that `own` does not name, in any case.
fn add_headers(own: &mut BTreeMap<String, String>, under: BTreeMap<String, String>) {
    for (name, template) in under {
        if !own.keys().any(|k| k.eq_ignore_ascii_case(&name)) {
            own.insert(name, template);
        }
    }
}

/// What is wrong with the headers of an `errorBody`.
fn header_problems(headers: &BTreeMap<String, String>, out: &mut Vec<String>) {
    let token = |c: u8| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c);
    for (name, template) in headers {
        if name.is_empty() || !name.bytes().all(token) {
            out.push(format!(
                "errorBody names a header \"{name}\", which is not a header name."
            ));
        } else if name.eq_ignore_ascii_case("content-type") {
            out.push(
                "errorBody sets the header \"content-type\". Give it as \"contentType\"."
                    .to_owned(),
            );
        } else if name.eq_ignore_ascii_case("content-length") {
            out.push(
                "errorBody sets the header \"content-length\", which BLOK writes itself."
                    .to_owned(),
            );
        }
        unknown_names(&Value::String(template.clone()), out);
    }
}

/// Unix milliseconds as RFC 3339 in UTC.
fn iso(ms: u64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp_millis(i64::try_from(ms).ok()?)?;
    Some(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// `template` with each `${name}` replaced: alone in its text it keeps the value's type, and a
/// field whose value is absent is left out.
fn fill(template: &Value, values: &Value) -> Value {
    match template {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key, item, fill(item, values)))
                .filter(|(_, item, filled)| item.is_null() || !filled.is_null())
                .map(|(key, _, filled)| (key.clone(), filled))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => items.iter().map(|item| fill(item, values)).collect(),
        Value::String(text) => fill_text(text, values),
        other => other.clone(),
    }
}

fn fill_text(text: &str, values: &Value) -> Value {
    if let Some(name) = text.strip_prefix("${").and_then(|t| t.strip_suffix('}'))
        && NAMES.contains(&name)
    {
        return values[name].clone();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, name, after)) = next_name(rest) {
        out.push_str(before);
        match &values[name] {
            Value::Null => {}
            Value::String(s) => out.push_str(s),
            other => out.push_str(&other.to_string()),
        }
        rest = after;
    }
    out.push_str(rest);
    Value::String(out)
}

/// A header's value; `None` when it rendered to nothing, which sends no header.
fn header_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::Null => return None,
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    (!text.is_empty()).then_some(text)
}

/// The text before the first `${name}`, the name, and the text after it.
fn next_name(text: &str) -> Option<(&str, &str, &str)> {
    let (before, tail) = text.split_once("${")?;
    let (name, after) = tail.split_once('}')?;
    Some((before, name, after))
}

fn unknown_names(template: &Value, out: &mut Vec<String>) {
    match template {
        Value::Object(map) => map.values().for_each(|item| unknown_names(item, out)),
        Value::Array(items) => items.iter().for_each(|item| unknown_names(item, out)),
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some((_, name, after)) = next_name(rest) {
                if !NAMES.contains(&name) {
                    out.push(format!(
                        "errorBody reads \"${{{name}}}\"; it may read {}.",
                        NAMES.map(|n| format!("${{{n}}}")).join(", ")
                    ));
                }
                rest = after;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn shape(raw: Value) -> ErrorBody {
        serde_json::from_value(raw).unwrap()
    }

    fn sent(shape: &ErrorBody, status: u16, was: &Value, facts: ErrorFacts<'_>) -> (u16, Value) {
        let out = shape.render(status, was, facts);
        (out.status, out.body)
    }

    fn after(seconds: &str) -> ErrorFacts<'_> {
        ErrorFacts {
            retry_after: Some(seconds),
            ..ErrorFacts::default()
        }
    }

    #[test]
    fn a_name_alone_keeps_its_type_and_an_absent_one_drops_its_field() {
        let to = shape(json!({ "body": {
            "error": "${message}", "details": "${fields}", "s": "${status}", "note": "${code}: ${message}", "none": null
        } }));
        let was =
            json!({ "error": "not_found", "message": "No such ${code}.", "node": "db/query@1" });
        assert_eq!(
            sent(&to, 404, &was, ErrorFacts::default()),
            (
                404,
                json!({ "error": "No such ${code}.", "s": 404, "note": "not_found: No such ${code}.", "none": null })
            )
        );
        let fields = json!({ "error": "invalid_request", "message": "m", "fields": { "a": "b" } });
        assert_eq!(
            sent(&to, 422, &fields, ErrorFacts::default()).1["details"],
            json!({ "a": "b" })
        );
    }

    #[test]
    fn a_text_goes_out_as_it_is_unless_it_is_json() {
        let text = |kind: Option<&str>, body: Value| {
            let to = shape(json!({ "contentType": kind, "body": body }));
            let was = json!({ "error": "x", "message": "No" });
            let out = to.render(400, &was, ErrorFacts::default());
            out.text().map(str::to_owned)
        };
        let page = json!("<p>${message}</p>");
        let sent = Some("<p>No</p>".to_owned());
        assert_eq!(text(Some("text/html"), page.clone()), sent);
        assert_eq!(text(Some("Text/HTML; charset=utf-8"), page.clone()), sent);
        assert_eq!(text(Some("application/problem+json"), page.clone()), None);
        assert_eq!(
            text(Some("application/json; charset=utf-8"), page.clone()),
            None
        );
        assert_eq!(text(None, page), None);
        assert_eq!(text(Some("text/html"), json!({ "a": 1 })), None);
    }

    #[test]
    fn an_error_may_send_the_browser_on() {
        let to = shape(json!({ "codes": { "unauthenticated": {
            "status": 303,
            "headers": { "Location": "/login?why=${code}&returnTo=${path}" }
        } } }));
        assert_eq!(to.problems(), Vec::<String>::new());
        let was = json!({ "error": "unauthenticated", "message": "m" });
        let facts = ErrorFacts {
            url: Some("/orders?page=2&x=//evil"),
            ..ErrorFacts::default()
        };
        let out = to.render(401, &was, facts);
        assert_eq!(out.status, 303);
        let to_login = "/login?why=unauthenticated&returnTo=%2Forders%3Fpage%3D2%26x%3D%2F%2Fevil";
        assert_eq!(out.headers, [("Location".to_owned(), to_login.to_owned())]);

        let nowhere = shape(json!({ "codes": { "x": { "status": 303 }, "y": { "status": 200 } } }));
        let said = nowhere.problems().join(" ");
        assert!(
            said.contains("no header \"location\"") && said.contains("\"y\""),
            "{said}"
        );
    }

    #[test]
    fn an_error_gives_its_own_data() {
        let to = shape(json!({ "body": { "error": "${message}", "data": "${details}" } }));
        assert_eq!(to.problems(), Vec::<String>::new());
        let was = json!({ "error": "plan_limit", "message": "m" });
        let own = json!({ "limit": 5 });
        let facts = ErrorFacts {
            details: Some(&own),
            ..ErrorFacts::default()
        };
        assert_eq!(
            sent(&to, 402, &was, facts).1,
            json!({ "error": "m", "data": { "limit": 5 } })
        );
        assert_eq!(
            sent(&to, 402, &was, ErrorFacts::default()).1,
            json!({ "error": "m" })
        );
    }

    #[test]
    fn an_error_says_when_it_was_which_path_was_asked_for_and_each_problem() {
        let to = shape(json!({ "body": {
            "at": "${timestamp}", "path": "${path}", "errors": { "messages": "${problems}" }
        } }));
        assert_eq!(to.problems(), Vec::<String>::new());
        let was = json!({ "error": "invalid_request", "message": "m", "fields": { "a": "A?", "b": "B?" } });
        let facts = ErrorFacts {
            url: Some("/orders?page=2"),
            now_ms: 1_767_225_600_123,
            ..ErrorFacts::default()
        };
        assert_eq!(
            sent(&to, 422, &was, facts).1,
            json!({
                "at": "2026-01-01T00:00:00.123Z", "path": "/orders?page=2", "errors": { "messages": ["A?", "B?"] }
            })
        );
        let other = json!({ "error": "not_found", "message": "m" });
        assert_eq!(
            sent(&to, 404, &other, ErrorFacts::default()).1,
            json!({ "at": "1970-01-01T00:00:00.000Z", "errors": {} })
        );
    }

    #[test]
    fn a_code_has_its_own_status_and_body() {
        let to = shape(json!({
            "body": { "error": "${message}" },
            "codes": {
                "invalid_request": { "status": 400 },
                "rate_limited": { "body": { "title": "Slow down", "secondsUntilReset": "${retryAfter}" } }
            }
        }));
        let of = |code: &str| json!({ "error": code, "message": "m" });
        assert_eq!(
            sent(&to, 422, &of("invalid_request"), ErrorFacts::default()),
            (400, json!({ "error": "m" }))
        );
        assert_eq!(
            sent(&to, 429, &of("rate_limited"), after("7")).1,
            json!({ "title": "Slow down", "secondsUntilReset": 7 })
        );
    }

    #[test]
    fn a_spent_limit_says_what_is_left_in_a_type_of_its_own() {
        let to = shape(json!({
            "body": { "error": "${message}" },
            "codes": { "rate_limited": {
                "body": { "detail": "${remaining}/${limit}, ${retryAfter} s", "reset": "${reset}" },
                "contentType": "application/problem+json"
            } }
        }));
        assert_eq!(to.problems(), Vec::<String>::new());
        let left = Allowance {
            limit: 750,
            remaining: 0,
            reset_ms: 1_767_225_600_123,
        };
        let was = json!({ "error": "rate_limited", "message": "m" });
        assert_eq!(
            sent(
                &to,
                429,
                &was,
                ErrorFacts {
                    allowance: Some(&left),
                    ..after("7")
                }
            )
            .1,
            json!({ "detail": "0/750, 7 s", "reset": 1_767_225_600_123_u64 })
        );
        let kind = |code: &str| {
            let was = json!({ "error": code, "message": "m" });
            to.render(429, &was, ErrorFacts::default()).content_type
        };
        assert_eq!(
            kind("rate_limited"),
            Some("application/problem+json".to_owned())
        );
        assert_eq!(kind("not_found"), None);
    }

    #[test]
    fn a_cause_has_its_own_code_and_falls_back_to_the_general_one() {
        let to = shape(json!({
            "body": { "error": "${message}", "code": "${code}" },
            "codes": { "unauthenticated": { "status": 403 }, "invalid_json": { "status": 400 } }
        }));
        let render = |general: &str, code: &str| {
            let cause = ErrorCause {
                code: code.to_owned(),
                message: "Why".to_owned(),
            };
            let was = json!({ "error": general, "message": "In general" });
            sent(
                &to,
                422,
                &was,
                ErrorFacts {
                    cause: Some(&cause),
                    ..ErrorFacts::default()
                },
            )
        };
        assert_eq!(
            render("invalid_request", "invalid_json"),
            (400, json!({ "error": "Why", "code": "invalid_json" }))
        );
        assert_eq!(render("unauthenticated", "revoked").0, 403);
    }

    #[test]
    fn a_route_says_only_what_differs_from_blok_json() {
        let base = shape(json!({
            "body": { "error": "${message}" },
            "codes": { "invalid_request": { "status": 422, "body": { "bad": "${message}" } }, "rate_limited": { "status": 503 } }
        }));
        let own = shape(json!({ "codes": { "invalid_request": { "status": 400 } } }));
        let of = |code: &str| json!({ "error": code, "message": "m" });
        // Alone, it changes the status and leaves the body as BLOK writes it.
        assert_eq!(
            sent(&own, 422, &of("invalid_request"), ErrorFacts::default()),
            (400, of("invalid_request"))
        );
        let both = own.over(base);
        assert_eq!(
            sent(&both, 422, &of("invalid_request"), ErrorFacts::default()),
            (400, json!({ "bad": "m" }))
        );
        assert_eq!(
            sent(&both, 429, &of("rate_limited"), ErrorFacts::default()).0,
            503
        );
    }

    #[test]
    fn the_longest_prefix_wins() {
        let shapes: Vec<ErrorBodyOfPrefix> = serde_json::from_value(json!([
            { "prefix": "/api/", "body": { "a": 1 } },
            { "prefix": "/api/v3/", "body": { "b": 1 } }
        ]))
        .unwrap();
        let at = |path: &str| error_body_for(&shapes, path).and_then(|s| s.body);
        assert_eq!(at("/api/v3/runs"), Some(json!({ "b": 1 })));
        assert_eq!(at("/api/v1/runs"), Some(json!({ "a": 1 })));
        assert_eq!(at("/login"), None);
    }

    #[test]
    fn a_misspelled_name_or_a_success_status_is_a_problem() {
        let bad = shape(
            json!({ "body": { "error": ["${mesage}"] }, "codes": { "x": { "status": 200 } } }),
        );
        let said = bad.problems().join(" ");
        assert!(
            said.contains("${mesage}") && said.contains("400 to 599"),
            "{said}"
        );
    }

    #[test]
    fn an_error_answers_with_headers_of_its_own() {
        let base = shape(json!({
            "body": { "error": "${message}" },
            "headers": { "Cache-Control": "no-store", "X-Code": "${code}" },
            "codes": { "oidc_off": { "headers": { "x-should-retry": "true", "x-wait": "${retryAfter}" } } }
        }));
        let own = shape(json!({
            "codes": { "oidc_off": { "headers": { "X-Should-Retry": "false", "cache-control": "private" } } }
        }));
        let to = own.over(base);
        assert_eq!(to.problems(), Vec::<String>::new());
        let headers = |code: &str, facts| {
            let was = json!({ "error": code, "message": "m" });
            to.render(503, &was, facts).headers
        };
        let pair = |(name, value): (&str, &str)| (name.to_owned(), value.to_owned());
        // A header that renders to nothing is not sent.
        assert_eq!(
            headers("oidc_off", ErrorFacts::default()),
            [
                ("X-Code", "oidc_off"),
                ("X-Should-Retry", "false"),
                ("cache-control", "private")
            ]
            .map(pair)
        );
        assert!(headers("oidc_off", after("7")).contains(&pair(("x-wait", "7"))));
        assert_eq!(
            headers("not_found", ErrorFacts::default()),
            [("Cache-Control", "no-store"), ("X-Code", "not_found")].map(pair)
        );

        let bad = shape(json!({
            "headers": { "a b": "x", "Content-Type": "text/plain" },
            "codes": { "x": { "headers": { "x-a": "${wat}" } } }
        }));
        let said = bad.problems().join(" ");
        assert!(
            said.contains("\"a b\"") && said.contains("contentType") && said.contains("${wat}"),
            "{said}"
        );
    }
}
