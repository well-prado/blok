//! Credential redaction for trigger payloads before they reach durable storage (`RunJournal`).
//!
//! A run header keeps the trigger input so Studio can show it and `resume_run` can replay it.
//! Credentials must never land there: the authenticated `Principal` is stored on its own, and
//! secrets reach nodes only through contract-declared `connections` (S10).

use serde_json::Value;

/// Value persisted in place of a redacted credential.
pub const REDACTED: &str = "[REDACTED]";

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

/// Returns a copy of `input` that is safe to persist: every credential-bearing header under
/// `headers` and every value under `cookies` is replaced by [`REDACTED`]. Everything else is
/// kept verbatim.
pub fn redact_run_input(input: &Value) -> Value {
    let mut out = input.clone();
    let Value::Object(map) = &mut out else {
        return out;
    };
    if let Some(Value::Object(headers)) = map.get_mut("headers") {
        for (name, value) in headers.iter_mut() {
            if is_sensitive_header(name) {
                *value = Value::String(REDACTED.to_owned());
            }
        }
    }
    if let Some(Value::Object(cookies)) = map.get_mut("cookies") {
        for value in cookies.values_mut() {
            *value = Value::String(REDACTED.to_owned());
        }
    }
    out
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

    use super::{REDACTED, redact_run_input};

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
