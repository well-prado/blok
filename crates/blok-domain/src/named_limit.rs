//! blok.json `rateLimits` (BLOK-342, ADR 0070): one limit with a name, spent by every route under
//! its paths, that says on each answer how much is left.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::http_guard::{MAX_LIMIT, MAX_SHARED_MS, positive};

/// `"api": { "paths": ["/api/*"], "limit": 750, "refill": 250, "per": "10s", "headers": "x-ratelimit" }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedLimit {
    /// Whose requests spend it: `/api/v1/me`, `/api/v1/runs/:id` (one segment) or `/api/*` (all
    /// under it). Without any, only an `auth.verify` node picks this limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Paths among them that do not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
    /// The most requests a caller may send at once.
    pub limit: u32,
    /// How many come back every `per`, all together. Without it the whole `limit` is back at each
    /// `per` of the clock (60 per `1m`: at the start of each minute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refill: Option<u32>,
    pub per: String,
    /// `x-ratelimit`: every counted answer says `x-ratelimit-limit`, `-remaining` and `-reset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<String>,
    /// Count in the project database, for all replicas together.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

/// What an `auth.verify` node may say beside the caller's `subject`: `"rateLimit": { "key", "name" }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitClaim {
    /// Callers with one key spend one allowance (every key of an environment); the subject when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Another limit of `rateLimits` than the path's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a caller has left once a request was counted, or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowance {
    pub limit: u32,
    pub remaining: u32,
    /// When more comes back, in unix ms.
    pub reset_ms: u64,
}

/// How an allowance comes back: `refill` requests every `per_ms`, all together, up to `limit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refill {
    pub limit: i64,
    pub refill: i64,
    pub per_ms: i64,
}

/// What a caller spent, and when the `per_ms` under way began (unix ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    pub used: i64,
    pub since: i64,
}

impl Refill {
    /// `bucket` at `now`, with what came back since.
    #[must_use]
    pub fn settle(&self, bucket: Bucket, now: i64) -> Bucket {
        let times = ((now - bucket.since) / self.per_ms).max(0);
        Bucket {
            used: (bucket.used - times.saturating_mul(self.refill)).max(0),
            since: bucket.since + times * self.per_ms,
        }
    }

    /// How long until a settled `bucket` lets `cost` through, in ms.
    #[must_use]
    pub fn wait_ms(&self, bucket: Bucket, cost: i64, now: i64) -> i64 {
        let missing = (bucket.used + cost - self.limit).max(0);
        let times = missing / self.refill + i64::from(missing % self.refill > 0);
        (bucket.since + times.saturating_mul(self.per_ms) - now).max(0)
    }

    /// The longest an empty allowance takes to be whole again, in ms.
    #[must_use]
    pub const fn whole_ms(&self) -> i64 {
        let times = self.limit / self.refill + (self.limit % self.refill > 0) as i64;
        times.saturating_mul(self.per_ms)
    }
}

impl NamedLimit {
    /// `per` in milliseconds; an error for a limit nobody could count.
    pub fn per_ms(&self) -> Result<u64, String> {
        if !(1..=MAX_LIMIT).contains(&self.limit) {
            return Err(format!("limit must be from 1 to {MAX_LIMIT}."));
        }
        if self.refill.is_some_and(|n| n == 0 || n > self.limit) {
            return Err("refill must be from 1 to limit.".to_owned());
        }
        let per = positive(&self.per, "per")?;
        if self.shared && per > MAX_SHARED_MS {
            return Err("per is at most 31d when the limit is shared.".to_owned());
        }
        Ok(per)
    }

    /// How closely the limit names `path`, when it counts there.
    fn covers(&self, path: &str) -> Option<(bool, usize)> {
        if self.except.iter().any(|p| takes(p, path)) {
            return None;
        }
        let taking = self.paths.iter().filter(|p| takes(p, path));
        taking.map(|p| closeness(p)).max()
    }

    fn problems(&self) -> impl Iterator<Item = String> {
        let patterns = self.paths.iter().chain(&self.except);
        let broken = patterns.filter(|p| !is_pattern(p)).map(|p| {
            format!("\"{p}\" is not a path: write /api/v1/me, /api/v1/runs/:id or /api/*.")
        });
        let header = self
            .headers
            .iter()
            .filter(|name| !crate::response::is_token(name))
            .map(|name| format!("headers \"{name}\" is not the start of a header name."));
        self.per_ms().err().into_iter().chain(broken).chain(header)
    }
}

/// The limit a request to `path` spends: of those that take it, the one that names it most closely.
#[must_use]
pub fn limit_for<'a>(limits: &'a BTreeMap<String, NamedLimit>, path: &str) -> Option<&'a str> {
    limits
        .iter()
        .filter_map(|(name, limit)| Some((limit.covers(path)?, name)))
        .max_by_key(|(closeness, _)| *closeness)
        .map(|(_, name)| name.as_str())
}

/// What is wrong with blok.json `rateLimits`, one message each.
#[must_use]
pub fn limit_problems(limits: &BTreeMap<String, NamedLimit>) -> Vec<String> {
    let of = |(name, limit): (&String, &NamedLimit)| {
        let said = |why| format!("blok.json rateLimits.{name}: {why}");
        limit.problems().map(said).collect::<Vec<_>>()
    };
    limits.iter().flat_map(of).collect()
}

/// A whole path before a `/*`, then the one with more of its own text.
fn closeness(pattern: &str) -> (bool, usize) {
    let named = |segment: &&str| !segment.starts_with(':') && *segment != "*";
    let own = pattern.split('/').filter(named).map(|s| s.len() + 1).sum();
    (!pattern.ends_with("/*"), own)
}

/// Whether `pattern` takes `path`, a slash at its end aside.
fn takes(pattern: &str, path: &str) -> bool {
    let mut segments = path.trim_end_matches('/').split('/');
    for own in pattern.trim_end_matches('/').split('/') {
        if own == "*" {
            return segments.next().is_some();
        }
        match segments.next() {
            Some(segment) if own == segment || (own.starts_with(':') && !segment.is_empty()) => {}
            _ => return false,
        }
    }
    segments.next().is_none()
}

fn is_pattern(pattern: &str) -> bool {
    let own = pattern.strip_suffix("/*").unwrap_or(pattern);
    pattern.starts_with('/') && !own.contains(['*', '?', '#', ' '])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn limits(raw: serde_json::Value) -> BTreeMap<String, NamedLimit> {
        serde_json::from_value(raw).unwrap()
    }

    #[test]
    fn the_limit_that_names_a_path_most_closely_counts_there() {
        let all = limits(json!({
            "api": { "paths": ["/api/*"], "except": ["/api/v1/timezones", "/api/v1/runs/:id/logs", "/api/v1/packets/*"], "limit": 750, "per": "10s" },
            "deploy": { "paths": ["/api/v1/deployments", "/api/:version/deployments/*"], "limit": 1500, "per": "10s" },
            "token": { "limit": 60, "per": "1m" }
        }));
        let at = |path| limit_for(&all, path);
        assert_eq!(at("/api/v1/runs"), Some("api"));
        assert_eq!(at("/api/v1/runs/"), Some("api"));
        assert_eq!(at("/api/v1/runs/run_1"), Some("api"));
        for out in [
            "/api/v1/timezones",
            "/api/v1/timezones/",
            "/api/v1/runs/run_1/logs",
            "/api/v1/packets/a/b",
            "/api",
            "/apis/x",
            "/",
        ] {
            assert_eq!(at(out), None, "{out}");
        }
        assert_eq!(at("/api/v1/deployments"), Some("deploy"));
        assert_eq!(at("/api/v3/deployments/d_1/start"), Some("deploy"));
        assert_eq!(at("/api/v1/timezones/x"), Some("api"));
    }

    #[test]
    fn an_allowance_comes_back_in_steps() {
        let of = Refill {
            limit: 750,
            refill: 250,
            per_ms: 10_000,
        };
        let spent = Bucket {
            used: 750,
            since: 1_000,
        };
        let at = |now| of.settle(spent, now);
        assert_eq!(at(10_999), spent);
        assert_eq!(of.wait_ms(spent, 1, 10_999), 1);
        assert_eq!(of.wait_ms(spent, 251, 1_000), 20_000);
        assert_eq!((at(11_000).used, at(11_000).since), (500, 11_000));
        assert_eq!((at(39_999).used, at(39_999).since), (0, 31_000));
        assert_eq!(of.whole_ms(), 30_000);
        // A clock that went back gives nothing back and takes nothing away.
        assert_eq!(at(0), spent);
    }

    #[test]
    fn a_whole_path_wins_over_a_longer_group() {
        let all = limits(json!({
            "group": { "paths": ["/api/v1/deployments/*"], "limit": 1, "per": "1s" },
            "one": { "paths": ["/api/:v/deployments/:id"], "limit": 1, "per": "1s" }
        }));
        assert_eq!(limit_for(&all, "/api/v1/deployments/d"), Some("one"));
    }

    #[test]
    fn what_nobody_could_count_is_a_problem() {
        let all = limits(json!({
            "a": { "paths": ["api/*", "/x/*/y"], "limit": 0, "per": "1m" },
            "b": { "limit": 5, "refill": 6, "per": "1m", "headers": "x ratelimit" },
            "c": { "limit": 5, "per": "0s" },
            "d": { "limit": 5, "per": "40d", "shared": true },
            "ok": { "paths": ["/*"], "limit": 5, "refill": 5, "per": "40d", "headers": "x-ratelimit" }
        }));
        let said = limit_problems(&all).join("\n");
        for part in [
            "rateLimits.a: limit must",
            "\"api/*\" is not a path",
            "\"/x/*/y\" is not a path",
            "rateLimits.b: refill",
            "\"x ratelimit\"",
            "rateLimits.c: per",
            "rateLimits.d: per",
        ] {
            assert!(said.contains(part), "{part} in {said}");
        }
        assert!(!said.contains("rateLimits.ok"), "{said}");
    }
}
