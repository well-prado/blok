//! `limit/check@1`: a rate limit by key on the project database (card attempts per customer, logins
//! per address, antifraud velocity). Each allowed call counts `cost`; a refused one counts
//! nothing. `fixed` counts per window aligned to 1970; `sliding` (the default) also counts the
//! previous window, weighted by how much of it still overlaps the last `windowMs`, so a burst at
//! a window's edge cannot pass twice the limit. With `refill`, `limit` calls may pass at once and
//! `refill` of them come back every `windowMs`, all together. Answers `{allowed, remaining, resetAt,
//! retryAfterMs}`; a route answers 429 with `"if": "${limit.allowed} == false"`.

use std::sync::Arc;

use blok_domain::{BlokError, Bucket, NodeContract, Refill};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{NodeHandler, SqlGateway, SqlResult, SqlStatement};
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, MAX_MS, bounded, cell, database, db_node, iso_ms, key, statement};

pub const ID: &str = "limit/check@1";

const MAX_LIMIT: i64 = 1_000_000_000;

/// Counts `$3` in window `$2` only while `(hits + $3) * $5 + previous hits * $7 <= $8`: the
/// inserted row and the updated one check the same sum, so a refused call writes nothing.
const HIT: &str = "INSERT INTO blok_limits (limit_key, window_start_ms, hits, expires_at_ms)
    SELECT $1, $2, $3, $4
    WHERE $3 * $5 + COALESCE((SELECT p.hits FROM blok_limits p
        WHERE p.limit_key = $1 AND p.window_start_ms = $6), 0) * $7 <= $8
    ON CONFLICT (limit_key, window_start_ms) DO UPDATE SET hits = blok_limits.hits + excluded.hits
    WHERE (blok_limits.hits + excluded.hits) * $5 + COALESCE((SELECT p.hits FROM blok_limits p
        WHERE p.limit_key = $1 AND p.window_start_ms = $6), 0) * $7 <= $8
    RETURNING hits, COALESCE((SELECT p.hits FROM blok_limits p
        WHERE p.limit_key = $1 AND p.window_start_ms = $6), 0) AS before";

const COUNTS: &str = "SELECT window_start_ms, hits FROM blok_limits
    WHERE limit_key = $1 AND window_start_ms IN ($2, $3)";

/// Counts `$2` in the bucket of `$1` while what is used, less what came back, stays within `$3`.
/// The bucket is one row, in the window 0 no counted window has: `hits` is what is used, and
/// `expires_at_ms` the start of the `$5` ms under way plus `$6`, the time in which all comes back,
/// so a row past it says no more than no row.
const TAKE: &str = "INSERT INTO blok_limits (limit_key, window_start_ms, hits, expires_at_ms)
    VALUES ($1, 0, $2, $7 + $6)
    ON CONFLICT (limit_key, window_start_ms) DO UPDATE SET
        hits = excluded.hits + CASE
            WHEN $7 >= blok_limits.expires_at_ms THEN 0
            WHEN $7 < blok_limits.expires_at_ms - $6 THEN blok_limits.hits
            WHEN blok_limits.hits > ($7 - blok_limits.expires_at_ms + $6) / $5 * $4
                THEN blok_limits.hits - ($7 - blok_limits.expires_at_ms + $6) / $5 * $4
            ELSE 0 END,
        expires_at_ms = CASE
            WHEN $7 < blok_limits.expires_at_ms - $6 THEN blok_limits.expires_at_ms
            ELSE blok_limits.expires_at_ms + ($7 - blok_limits.expires_at_ms + $6) / $5 * $5 END
    WHERE excluded.hits + CASE
            WHEN $7 >= blok_limits.expires_at_ms THEN 0
            WHEN $7 < blok_limits.expires_at_ms - $6 THEN blok_limits.hits
            WHEN blok_limits.hits > ($7 - blok_limits.expires_at_ms + $6) / $5 * $4
                THEN blok_limits.hits - ($7 - blok_limits.expires_at_ms + $6) / $5 * $4
            ELSE 0 END <= $3
    RETURNING hits, expires_at_ms";

const BUCKET: &str = "SELECT hits, expires_at_ms FROM blok_limits
    WHERE limit_key = $1 AND window_start_ms = 0";

/// Input `{key, limit, windowMs, mode?, refill?, cost?}`; output `{allowed, remaining, resetAt,
/// retryAfterMs}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks and counts a rate limit by key on the project database, in a fixed or sliding window, or a bucket that refills in steps.",
            "input": { "type": "object", "additionalProperties": false, "required": ["key", "limit", "windowMs"],
                "properties": {
                    "key": { "type": "string", "description": "Like \"login:${request.ip}\"." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Calls (or cost) allowed per window." },
                    "windowMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS },
                    "mode": { "type": "string", "enum": ["sliding", "fixed"], "default": "sliding" },
                    "refill": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Instead of mode: limit calls may pass at once, and this many come back every windowMs, all together; at most limit." },
                    "cost": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "default": 1, "description": "What this call counts; at most limit." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["allowed", "remaining", "resetAt", "retryAfterMs"],
                "properties": {
                    "allowed": { "type": "boolean" },
                    "remaining": { "type": "integer", "description": "What may still pass now." },
                    "resetAt": { "type": "string", "description": "When the current window ends, or more calls come back." },
                    "retryAfterMs": { "type": "integer", "description": "0 when allowed; else how long until a call of this cost may pass (a Retry-After)." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The key is blank or longer than 512 characters, or limit, windowMs, cost or refill is out of range (cost or refill above limit)." }
        }),
    )
}

pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    db_node(contract(), run, deps)
}

fn run<'a>(
    input: &'a Value,
    ctx: &'a NodeContext,
    now: i64,
) -> BoxFuture<'a, Result<Value, BlokError>> {
    Box::pin(check(input, ctx, now))
}

/// One window's arithmetic: `(hits + cost) * unit + previous * weight <= cap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    start: i64,
    length: i64,
    sliding: bool,
    limit: i64,
    cost: i64,
}

impl Window {
    fn unit(&self) -> i64 {
        if self.sliding { self.length } else { 1 }
    }

    fn weight(&self, now: i64) -> i64 {
        if self.sliding {
            self.length - (now - self.start)
        } else {
            0
        }
    }

    fn cap(&self) -> i64 {
        self.limit.saturating_mul(self.unit())
    }
}

async fn check(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let key = key(input, ctx)?;
    let limit = bounded(input, "limit", (1, MAX_LIMIT), None, ctx)?;
    let length = bounded(input, "windowMs", (1, MAX_MS), None, ctx)?;
    let cost = bounded(input, "cost", (1, limit), Some(1), ctx)?;
    let sliding = input.get("mode").and_then(Value::as_str) != Some("fixed");
    let db = database(ctx, ID)?;
    let db = if ctx.run_id.is_none() {
        Counts::Unflushed(db.as_ref())
    } else {
        Counts::Kept(db.as_ref())
    };
    let counted = if input.get("refill").is_some_and(|v| !v.is_null()) {
        let refill = Refill {
            limit,
            refill: bounded(input, "refill", (1, limit), None, ctx)?,
            per_ms: length,
        };
        take(db, &key, refill, cost, now).await?
    } else {
        count(db, &key, (limit, length, sliding), cost, now).await?
    };
    Ok(json!({
        "allowed": counted.allowed,
        "remaining": counted.remaining,
        "resetAt": iso_ms(counted.reset_at),
        "retryAfterMs": counted.retry_after_ms,
    }))
}

/// The database, and how a count is written there.
#[derive(Clone, Copy)]
pub(crate) enum Counts<'a> {
    /// As any write.
    Kept(&'a dyn SqlGateway),
    /// Without waiting for the disk: a request limit the host counts before a run. What a crash of
    /// the database forgets lets a caller send that much again.
    Unflushed(&'a dyn SqlGateway),
}

impl<'a> Counts<'a> {
    const fn sql(self) -> &'a dyn SqlGateway {
        match self {
            Self::Kept(db) | Self::Unflushed(db) => db,
        }
    }

    async fn write(self, statement: SqlStatement) -> Result<SqlResult, BlokError> {
        match self {
            Self::Kept(db) => {
                let mut done = db.run(&[statement]).await?;
                Ok(done.pop().unwrap_or_default())
            }
            Self::Unflushed(db) => db.run_unflushed(&statement).await,
        }
    }
}

/// What one count found.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Counted {
    pub allowed: bool,
    pub remaining: i64,
    pub reset_at: i64,
    pub retry_after_ms: i64,
}

/// What `key` counted in the windows that start at `start` and `previous`.
async fn hits(
    db: &dyn SqlGateway,
    key: &str,
    start: i64,
    previous: i64,
) -> Result<(i64, i64), BlokError> {
    let counts = statement(COUNTS, vec![json!(key), json!(start), json!(previous)]);
    let done = db.run(&[counts]).await?;
    let hits_in = |at: i64| {
        let rows = done.first().map(|r| r.rows.as_slice()).unwrap_or_default();
        rows.iter()
            .find(|row| cell(row, "window_start_ms") == Some(at))
            .and_then(|row| cell(row, "hits"))
            .unwrap_or(0)
    };
    Ok((hits_in(start), hits_in(previous)))
}

/// What is left of a window of `key`, without counting a call.
pub(crate) async fn peek(
    db: &dyn SqlGateway,
    key: &str,
    (limit, length, sliding): (i64, i64, bool),
    now: i64,
) -> Result<Counted, BlokError> {
    let w = Window {
        start: now - now.rem_euclid(length),
        length,
        sliding,
        limit,
        cost: 1,
    };
    let (hits, before) = hits(db, key, w.start, w.start - length).await?;
    let before = if sliding { before } else { 0 };
    let remaining = remaining(&w, now, hits, before);
    Ok(Counted {
        allowed: remaining > 0,
        remaining,
        reset_at: w.start.saturating_add(length),
        retry_after_ms: 0,
    })
}

/// Counts `cost` calls of `key` in a window of `(limit, length in ms, sliding)`, unless they
/// would pass the limit: a refused count writes nothing.
pub(crate) async fn count(
    db: Counts<'_>,
    key: &str,
    (limit, length, sliding): (i64, i64, bool),
    cost: i64,
    now: i64,
) -> Result<Counted, BlokError> {
    let start = now - now.rem_euclid(length);
    let w = Window {
        start,
        length,
        sliding,
        limit,
        cost,
    };
    let previous = start - length;
    let params = vec![
        json!(key),
        json!(start),
        json!(cost),
        json!(start.saturating_add(length.saturating_mul(2))),
        json!(w.unit()),
        json!(previous),
        json!(w.weight(now)),
        json!(w.cap()),
    ];
    let counted = db.write(statement(HIT, params)).await?;
    let allowed = !counted.rows.is_empty();
    let (hits, before) = if allowed {
        let read = |name: &str| counted.rows.first().and_then(|row| cell(row, name));
        (read("hits").unwrap_or(cost), read("before").unwrap_or(0))
    } else {
        hits(db.sql(), key, start, previous).await?
    };
    let before = if sliding { before } else { 0 };
    Ok(Counted {
        allowed,
        remaining: remaining(&w, now, hits, before),
        reset_at: start.saturating_add(length),
        retry_after_ms: if allowed {
            0
        } else {
            retry_after(&w, now, hits, before)
        },
    })
}

/// Counts `cost` calls of `key` in its bucket, unless they would pass what is left.
async fn take(
    db: Counts<'_>,
    key: &str,
    of: Refill,
    cost: i64,
    now: i64,
) -> Result<Counted, BlokError> {
    // A limit that changed starts anew: the row says when it began only by its own numbers.
    let key = json!(format!("{key}:{}/{}/{}", of.limit, of.refill, of.per_ms));
    let whole = of.whole_ms();
    let params = vec![
        key.clone(),
        json!(cost),
        json!(of.limit),
        json!(of.refill),
        json!(of.per_ms),
        json!(whole),
        json!(now),
    ];
    let mut done = db.write(statement(TAKE, params)).await?;
    let allowed = !done.rows.is_empty();
    if !allowed {
        let bucket = db.sql().run(&[statement(BUCKET, vec![key])]).await?;
        done = bucket.into_iter().next().unwrap_or_default();
    }
    let read = |name: &str| done.rows.first().and_then(|row| cell(row, name));
    let bucket = Bucket {
        used: read("hits").unwrap_or(cost),
        since: read("expires_at_ms").map_or(now, |at| at - whole),
    };
    let bucket = of.settle(bucket, now);
    Ok(Counted {
        allowed,
        remaining: (of.limit - bucket.used).max(0),
        reset_at: bucket.since.saturating_add(of.per_ms),
        retry_after_ms: if allowed {
            0
        } else {
            of.wait_ms(bucket, cost, now).max(1)
        },
    })
}

/// The most that would pass now.
fn remaining(w: &Window, now: i64, hits: i64, before: i64) -> i64 {
    let room = i128::from(w.cap()) - i128::from(before) * i128::from(w.weight(now));
    let passing = room.div_euclid(i128::from(w.unit())) - i128::from(hits);
    i64::try_from(passing.max(0)).unwrap_or(i64::MAX)
}

/// How long until a call of `cost` would pass, if nothing else is counted meanwhile: in a sliding
/// window the previous window's weight falls as time goes on, then this window becomes the
/// previous one.
fn retry_after(w: &Window, now: i64, hits: i64, before: i64) -> i64 {
    let end = w.start.saturating_add(w.length);
    if !w.sliding {
        return (end - now).max(1);
    }
    let (cap, length) = (i128::from(w.cap()), i128::from(w.length));
    let slack = cap - i128::from(hits + w.cost) * length;
    let at = if slack >= 0 {
        // weight = length - elapsed must fall to slack / before.
        let elapsed = if before == 0 {
            0
        } else {
            length - slack / i128::from(before)
        };
        i128::from(w.start) + elapsed
    } else if hits == 0 {
        i128::from(end)
    } else {
        let slack = cap - i128::from(w.cost) * length;
        i128::from(end) + length - slack / i128::from(hits)
    };
    i64::try_from((at - i128::from(now)).max(1)).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(sliding: bool) -> Window {
        Window {
            start: 1_000,
            length: 1_000,
            sliding,
            limit: 10,
            cost: 1,
        }
    }

    #[test]
    fn fixed_windows_count_only_their_own_hits() {
        let w = window(false);
        assert_eq!(remaining(&w, 1_500, 4, 99), 6);
        assert_eq!(retry_after(&w, 1_500, 10, 0), 500);
    }

    #[test]
    fn sliding_windows_weigh_the_previous_one() {
        let w = window(true);
        // Half of the previous window still overlaps: 10 previous hits count as 5.
        assert_eq!(remaining(&w, 1_500, 2, 10), 3);
        // Full: 5 + 5 = 10. One more passes once the previous weighs 4 or less: 600 ms in.
        assert_eq!(retry_after(&w, 1_500, 5, 10), 100);
        // This window alone is full: wait into the next, until it weighs 9 or less of 10.
        assert_eq!(retry_after(&w, 1_500, 10, 0), 600);
    }
}
