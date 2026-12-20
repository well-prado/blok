//! What an http trigger asks of its callers before it runs (ADR 0028): an `Idempotency-Key`, and
//! at most so many requests per caller. Also the JSON Schema of an http trigger.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ir::parse_duration_ms;

/// How long an answer is kept for replay when `idempotency.ttl` is not given.
pub const IDEMPOTENCY_TTL_MS: u64 = 86_400_000;

/// `"idempotency": { "required": true, "ttl": "24h" }`: a request with an `Idempotency-Key`
/// header runs once; a retry with the same key gets the first answer back.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpIdempotency {
    /// A request without the header is refused with 400.
    #[serde(default)]
    pub required: bool,
    /// How long the answer is kept after the request ends (`24h` when absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl HttpIdempotency {
    pub fn ttl_ms(&self) -> Result<u64, String> {
        self.ttl.as_deref().map_or(Ok(IDEMPOTENCY_TTL_MS), |raw| {
            positive(raw, "idempotency.ttl")
        })
    }
}

/// Whose requests a rate limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RateLimitBy {
    /// The authenticated subject; the client's IP address when the caller is anonymous.
    #[default]
    Subject,
    /// The client's IP address.
    Ip,
}

/// `"rateLimit": { "limit": 10, "per": "1m", "by": "ip" }`: each caller gets `limit` requests per
/// `per` on each replica (a burst of `limit`, refilled evenly); the next one gets 429.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpRateLimit {
    pub limit: u32,
    pub per: String,
    #[serde(default)]
    pub by: RateLimitBy,
}

impl HttpRateLimit {
    /// The window in milliseconds; an error for a zero limit or window.
    pub fn per_ms(&self) -> Result<u64, String> {
        if self.limit == 0 {
            return Err("rateLimit.limit must be at least 1.".to_owned());
        }
        positive(&self.per, "rateLimit.per")
    }
}

fn positive(raw: &str, field: &str) -> Result<u64, String> {
    match parse_duration_ms(raw) {
        Ok(0) => Err(format!("{field} must be longer than 0.")),
        Ok(ms) => Ok(ms),
        Err(why) => Err(format!("{field}: {why}")),
    }
}

/// The JSON Schema of `trigger.http` in a workflow file.
pub fn http_trigger_schema() -> Value {
    let duration = json!({ "type": "string", "pattern": "^\\s*[0-9]+\\s*(ms|s|m|h|d)\\s*$" });
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "required": ["method", "path"],
        "additionalProperties": false,
        "properties": {
            "method": { "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"] },
            "path": { "type": "string", "pattern": "^/" },
            "query": {
                "type": "object",
                "description": "The query string's JSON schema, or { \"$ref\": \"../../../schemas/<name>.json\" }: each value becomes the integer, number or boolean its property declares, and a query it refuses answers 400 invalid_request."
            },
            "body": {
                "type": "object",
                "description": "The request body's JSON schema, or { \"$ref\": \"../../../schemas/<name>.json\" }: a form's text becomes the integer, number or boolean its property declares (an empty input for a field that is not text counts as left out), and a body it refuses answers 422 invalid_request with an error per field (a page app's form goes back with them as errors.<field>)."
            },
            "accept": { "type": "string" },
            "status": { "type": "integer", "minimum": 100, "maximum": 599 },
            "errors": {
                "type": "object",
                "additionalProperties": { "type": "integer", "minimum": 100, "maximum": 599 }
            },
            "signature": {
                "type": "object",
                "required": ["scheme", "secret"],
                "additionalProperties": false,
                "properties": {
                    "scheme": { "enum": ["standard", "stripe", "github", "hmac"] },
                    "secret": { "type": "string" },
                    "header": { "type": "string" },
                    "encoding": { "enum": ["hex", "base64"] },
                    "prefix": { "type": "string" }
                }
            },
            "auth": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "mode": { "enum": ["required", "optional", "public"] },
                    "roles": strings,
                    "scopes": strings
                }
            },
            "idempotency": {
                "type": "object",
                "additionalProperties": false,
                "properties": { "required": { "type": "boolean" }, "ttl": duration }
            },
            "rateLimit": {
                "type": "object",
                "required": ["limit", "per"],
                "additionalProperties": false,
                "properties": {
                    "limit": { "type": "integer", "minimum": 1 },
                    "per": duration,
                    "by": { "enum": ["subject", "ip"] }
                }
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn durations_default_and_refuse_zero() {
        assert_eq!(HttpIdempotency::default().ttl_ms(), Ok(IDEMPOTENCY_TTL_MS));
        let idem: HttpIdempotency = serde_json::from_value(json!({ "ttl": "1h" })).unwrap();
        assert_eq!(idem.ttl_ms(), Ok(3_600_000));
        let zero: HttpIdempotency = serde_json::from_value(json!({ "ttl": "0s" })).unwrap();
        assert!(zero.ttl_ms().unwrap_err().contains("idempotency.ttl"));
        let limit: HttpRateLimit =
            serde_json::from_value(json!({ "limit": 0, "per": "1m" })).unwrap();
        assert!(limit.per_ms().is_err());
        assert_eq!(limit.by, RateLimitBy::Subject);
    }

    #[test]
    fn a_misspelled_field_is_refused() {
        let typo = serde_json::from_value::<HttpIdempotency>(json!({ "requried": true }));
        assert!(typo.is_err());
    }
}
