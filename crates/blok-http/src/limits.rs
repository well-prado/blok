//! blok.json `rateLimits` (BLOK-342, ADR 0070): limits with a name, each spent by every route under
//! its paths, whose answers say what is left. Counted in this process's memory, or with `shared`
//! in the project database for all replicas together.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use blok_domain::{
    Allowance, Bucket, ErrorBodyOfPrefix, NamedLimit, Principal, RateLimitClaim, Refill,
    error_body_for, limit_for, limit_problems,
};
use blok_engine::Engine;
use serde_json::{Value, json};

use crate::handler::{Asked, HttpAnswer, HttpRequest, bearer_token, reshape};
use crate::rate_limit::{FIRST_SWEEP, hashed, too_many, whole_seconds};
use crate::shared_count::SharedCount;

/// Whose allowance a request spends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Payer {
    key: String,
    /// The limit the caller's `auth.verify` node picked over the path's.
    limit: Option<String>,
}

impl Payer {
    pub(crate) fn principal(principal: &Principal) -> Self {
        Self::of("subject", &principal.subject)
    }

    /// The caller an `auth.verify` node found, and what it said of its limit.
    pub(crate) fn verified(principal: &Principal, claim: RateLimitClaim) -> Self {
        let payer = claim
            .key
            .map_or_else(|| Self::principal(principal), |key| Self::of("key", &key));
        Self {
            limit: claim.name,
            ..payer
        }
    }

    /// A credential nobody knows, by its hash.
    pub(crate) fn credential(credential: &str) -> Self {
        Self::of("credential", &hashed(credential))
    }

    pub(crate) fn address(ip: Option<&str>) -> Self {
        Self::of("ip", ip.unwrap_or("unknown"))
    }

    /// Kinds never meet: a subject that reads like an address has an allowance of its own.
    fn of(kind: &str, who: &str) -> Self {
        Self {
            key: format!("{kind}:{who}"),
            limit: None,
        }
    }
}

/// What the count of one request says on its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Counted {
    pub(crate) allowance: Allowance,
    /// Seconds to wait, when the request is refused.
    pub(crate) wait: Option<u64>,
    headers: Option<String>,
}

impl Counted {
    /// The 429 of a refused request.
    pub(crate) fn refusal(&self) -> Option<HttpAnswer> {
        self.wait.map(too_many)
    }

    /// `ans` with what is left, unless the route says so itself.
    pub(crate) fn stamp(&self, ans: &mut HttpAnswer) {
        let Some(prefix) = &self.headers else {
            return;
        };
        let Allowance {
            limit,
            remaining,
            reset_ms,
        } = self.allowance;
        for (what, value) in [
            ("limit", u64::from(limit)),
            ("remaining", u64::from(remaining)),
            ("reset", reset_ms),
        ] {
            let name = format!("{prefix}-{what}");
            if !ans
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                ans.headers.push((name, value.to_string()));
            }
        }
    }
}

/// The limits of blok.json `rateLimits` and their counts.
#[derive(Debug, Default)]
pub struct NamedLimits {
    limits: BTreeMap<String, NamedLimit>,
    counters: BTreeMap<String, Counter>,
    /// blok.json `defaults.errorBody`, for the 404 and the 429 of a path no route has.
    shapes: Vec<ErrorBodyOfPrefix>,
}

impl NamedLimits {
    /// An error names every limit that cannot be counted.
    pub fn new(
        limits: BTreeMap<String, NamedLimit>,
        shapes: Vec<ErrorBodyOfPrefix>,
    ) -> Result<Self, String> {
        let problems = limit_problems(&limits);
        if !problems.is_empty() {
            return Err(problems.join(" "));
        }
        let counters = limits
            .iter()
            .map(|(name, limit)| Ok((name.clone(), Counter::new(limit)?)))
            .collect::<Result<_, String>>()?;
        Ok(Self {
            limits,
            counters,
            shapes,
        })
    }

    /// The limit that counts at `path`.
    pub(crate) fn at(&self, path: &str) -> Option<&str> {
        limit_for(&self.limits, path)
    }

    /// Counts one request of `payer` by the limit it was given, else by `name`.
    pub(crate) async fn count(
        &self,
        engine: &Engine,
        name: &str,
        payer: &Payer,
        now_ms: u64,
    ) -> Option<Counted> {
        let picked = payer.limit.as_deref().filter(|picked| {
            let known = self.limits.contains_key(*picked);
            if !known {
                engine.logger().error(&format!(
                    "auth.verify picked the limit \"{picked}\", which blok.json rateLimits does not have; \"{name}\" counts instead."
                ));
            }
            known
        });
        let name = picked.unwrap_or(name);
        let (limit, counter) = (self.limits.get(name)?, self.counters.get(name)?);
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let (allowance, wait) = counter.take(engine, name, &payer.key, now).await;
        Some(Counted {
            allowance,
            wait,
            headers: limit.headers.clone(),
        })
    }

    /// Counts a request to a path no route has, by its Bearer token's hash or else its address:
    /// its `not_found` with what is left, or the 429 it gets instead, each as `defaults.errorBody`
    /// writes it. `None` when blok.json says nothing of that path.
    pub async fn unrouted(
        &self,
        engine: &Engine,
        request: &HttpRequest,
        (url, ip): (&str, Option<&str>),
        now_ms: u64,
        mut not_found: HttpAnswer,
    ) -> Option<HttpAnswer> {
        let path = url.split_once('?').map_or(url, |(path, _)| path);
        let shape = error_body_for(&self.shapes, path);
        let counted = match self.at(path) {
            Some(name) => {
                let payer =
                    bearer_token(request).map_or_else(|| Payer::address(ip), Payer::credential);
                self.count(engine, name, &payer, now_ms).await
            }
            None => None,
        };
        if shape.is_none() && counted.is_none() {
            return None;
        }
        if let Some(refused) = counted.as_ref().and_then(Counted::refusal) {
            not_found = refused;
        }
        if let Some(shape) = shape {
            let asked = Asked {
                url: Some(url),
                now_ms,
                counted: counted.as_ref(),
            };
            not_found = reshape(&shape, not_found, asked);
        } else if not_found.status == 404 {
            not_found.body = Value::Null;
        }
        if let Some(counted) = &counted {
            counted.stamp(&mut not_found);
        }
        Some(not_found)
    }
}

/// One limit's counts.
#[derive(Debug)]
struct Counter {
    /// What the limit is, in its own numbers: how it is counted and shown.
    limit: u32,
    refill: Refill,
    /// No `refill` of its own: whole again at each `per` of the clock.
    by_clock: bool,
    callers: Mutex<Callers>,
    shared: Option<SharedCount>,
    /// The last count failed: one log line when the database goes and none until it is back.
    down: AtomicBool,
}

#[derive(Debug)]
struct Callers {
    buckets: HashMap<String, Bucket>,
    sweep_at: usize,
}

impl Counter {
    fn new(config: &NamedLimit) -> Result<Self, String> {
        let limit = i64::from(config.limit);
        let per_ms = config.per_ms()?;
        let mut shared = json!({ "limit": limit, "windowMs": per_ms });
        match config.refill {
            Some(refill) => shared["refill"] = json!(refill),
            None => shared["mode"] = json!("fixed"),
        }
        Ok(Self {
            limit: config.limit,
            refill: Refill {
                limit,
                refill: config.refill.map_or(limit, i64::from),
                per_ms: i64::try_from(per_ms).unwrap_or(i64::MAX),
            },
            by_clock: config.refill.is_none(),
            callers: Mutex::new(Callers {
                buckets: HashMap::new(),
                sweep_at: FIRST_SWEEP,
            }),
            shared: config
                .shared
                .then(|| SharedCount::new(u64::from(config.limit), shared)),
            down: AtomicBool::new(false),
        })
    }

    /// Takes one request from `key`'s allowance; the seconds to wait when nothing is left.
    /// While the database does not answer, this replica counts alone: a limit never takes the
    /// routes down with it.
    async fn take(
        &self,
        engine: &Engine,
        name: &str,
        key: &str,
        now: i64,
    ) -> (Allowance, Option<u64>) {
        let Some(shared) = &self.shared else {
            return self.take_here(key, now);
        };
        let counted = self.take_shared(shared, engine, (name, key)).await;
        let was_down = self.down.swap(counted.is_err(), Ordering::Relaxed);
        counted.unwrap_or_else(|code| {
            if !was_down {
                engine.logger().error(&format!(
                    "blok.json rateLimits.{name}: the shared count failed ({code}); each replica counts alone until the database answers."
                ));
            }
            self.take_here(key, now)
        })
    }

    fn take_here(&self, key: &str, now: i64) -> (Allowance, Option<u64>) {
        let mut callers = self.callers.lock().unwrap_or_else(PoisonError::into_inner);
        if callers.buckets.len() >= callers.sweep_at {
            let spent = |bucket: &Bucket| self.refill.settle(*bucket, now).used > 0;
            callers.buckets.retain(|_, bucket| spent(bucket));
            // Many callers still counting: sweep again only once the map doubles.
            callers.sweep_at = FIRST_SWEEP.max(callers.buckets.len() * 2);
        }
        let fresh = Bucket {
            used: 0,
            since: if self.by_clock {
                now - now.rem_euclid(self.refill.per_ms)
            } else {
                now
            },
        };
        let known = callers.buckets.get_mut(key);
        let mut bucket = known
            .as_deref()
            .map_or(fresh, |known| self.refill.settle(*known, now));
        let wait = self.refill.wait_ms(bucket, 1, now);
        if wait == 0 {
            bucket.used += 1;
            match known {
                Some(known) => *known = bucket,
                None => drop(callers.buckets.insert(key.to_owned(), bucket)),
            }
        }
        drop(callers);
        let left = u32::try_from(self.refill.limit - bucket.used).unwrap_or(0);
        let reset = bucket.since.saturating_add(self.refill.per_ms);
        let wait = u64::try_from(wait).unwrap_or(0);
        (
            self.allowance(left, u64::try_from(reset).unwrap_or(0)),
            (wait > 0).then(|| whole_seconds(wait)),
        )
    }

    async fn take_shared(
        &self,
        shared: &SharedCount,
        engine: &Engine,
        (name, key): (&str, &str),
    ) -> Result<(Allowance, Option<u64>), String> {
        let key = format!("rateLimits:{name}:{}", hashed(key));
        let told = shared.take(engine, &key).await?;
        let left = u32::try_from(told.remaining).unwrap_or(u32::MAX);
        Ok((
            self.allowance(left, told.reset_ms),
            told.wait_ms.map(whole_seconds),
        ))
    }

    const fn allowance(&self, remaining: u32, reset_ms: u64) -> Allowance {
        Allowance {
            limit: self.limit,
            remaining,
            reset_ms,
        }
    }
}

/// `value`'s claim beside the principal, when an `auth.verify` node made one.
pub(crate) fn claim_of(output: &Value) -> RateLimitClaim {
    output
        .get("rateLimit")
        .and_then(|claim| serde_json::from_value(claim.clone()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn counter(raw: Value) -> Counter {
        Counter::new(&serde_json::from_value(raw).unwrap()).unwrap()
    }

    #[test]
    fn a_burst_then_what_came_back() {
        let api = counter(json!({ "limit": 3, "refill": 2, "per": "10s" }));
        let left = |now| {
            let (a, wait) = api.take_here("a", now);
            (a.remaining, a.reset_ms, wait)
        };
        assert_eq!(left(500), (2, 10_500, None));
        assert_eq!(left(600), (1, 10_500, None));
        assert_eq!(left(700), (0, 10_500, None));
        assert_eq!(left(800), (0, 10_500, Some(10)));
        assert_eq!(left(10_499), (0, 10_500, Some(1)));
        assert_eq!(left(10_500), (1, 20_500, None));
        assert_eq!(api.take_here("b", 800).0.remaining, 2);
        // Never more than the limit, however long the pause.
        assert_eq!(left(1_000_000), (2, 1_000_500, None));
    }

    #[test]
    fn without_a_refill_it_is_the_clocks_window() {
        let token = counter(json!({ "limit": 2, "per": "1m" }));
        let left = |now| {
            let (a, wait) = token.take_here("a", now);
            (a.remaining, a.reset_ms, wait)
        };
        assert_eq!(left(59_000), (1, 60_000, None));
        assert_eq!(left(59_500), (0, 60_000, None));
        assert_eq!(left(59_900), (0, 60_000, Some(1)));
        assert_eq!(left(60_000), (1, 120_000, None));
    }

    #[test]
    fn whole_allowances_are_swept() {
        let api = counter(json!({ "limit": 5, "refill": 1, "per": "1s" }));
        for i in 0..FIRST_SWEEP {
            api.take_here(&i.to_string(), 0);
        }
        api.take_here("late", 5_000);
        assert_eq!(api.callers.lock().unwrap().buckets.len(), 1);
    }
}
