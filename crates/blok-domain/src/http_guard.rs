//! What an http trigger asks of its callers before it runs (ADR 0028): an `Idempotency-Key`, and
//! at most so many requests per caller.

use serde::{Deserialize, Serialize};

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
    /// The cookie of a session the app opens itself: an anonymous caller's keys are scoped by its
    /// value, so nobody without that session is answered from the store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cookie: Option<String>,
    /// Error codes whose answer frees the key instead of being replayed: a retry with the same key
    /// runs again. Only for errors that mean nothing was done (`refund_unavailable`, a 503).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_on: Vec<String>,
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
    /// Count in the project database, so the limit holds for all replicas together, in a sliding
    /// window; one database round trip per request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

/// The longest window `limit/check@1` counts.
pub(crate) const MAX_SHARED_MS: u64 = 31 * 24 * 3_600 * 1_000;

impl HttpRateLimit {
    /// The window in milliseconds; an error for a zero limit or window.
    pub fn per_ms(&self) -> Result<u64, String> {
        if self.limit == 0 {
            return Err("rateLimit.limit must be at least 1.".to_owned());
        }
        let per = positive(&self.per, "rateLimit.per")?;
        if self.shared && per > MAX_SHARED_MS {
            return Err("rateLimit.per is at most 31d when the limit is shared.".to_owned());
        }
        Ok(per)
    }
}

/// blok.json `"budgets": { "asaas": { "limit": 25000, "per": "12h" } }`: the calls all replicas
/// together may make with a connection, in a sliding window counted in the project database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionBudget {
    pub limit: u32,
    pub per: String,
}

impl ConnectionBudget {
    /// The window in milliseconds; an error for a zero limit, or a window of 0 or over 31 days.
    pub fn per_ms(&self) -> Result<u64, String> {
        if !(1..=MAX_LIMIT).contains(&self.limit) {
            return Err(format!("limit must be from 1 to {MAX_LIMIT}."));
        }
        let per = positive(&self.per, "per")?;
        if per > MAX_SHARED_MS {
            return Err("per is at most 31d.".to_owned());
        }
        Ok(per)
    }
}

/// The highest limit `limit/check@1` counts to.
pub(crate) const MAX_LIMIT: u32 = 1_000_000_000;

pub(crate) fn positive(raw: &str, field: &str) -> Result<u64, String> {
    match parse_duration_ms(raw) {
        Ok(0) => Err(format!("{field} must be longer than 0.")),
        Ok(ms) => Ok(ms),
        Err(why) => Err(format!("{field}: {why}")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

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
