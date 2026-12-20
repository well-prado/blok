//! `lock/acquire@1`: a lease lock by key, so one run at a time does what it guards (a payout per
//! merchant, a nightly job across replicas). Answers `{acquired, token, expiresAt}`: `acquired`
//! false while another holder's lease runs (`expiresAt` then says when it ends), and a lease that
//! ran out is taken over. The same step taking its lock again (a retry or replay) gets it back
//! with its token. `lock/release@1` frees it with the token.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{
    INVALID, MAX_MS, bounded, cell, database, db_node, first_row, iso_ms, key, owner, statement,
    token,
};

pub const ID: &str = "lock/acquire@1";

/// Takes a free or run-out lease, or renews the one this step holds (keeping its token). A row
/// another holder's lease still covers is left alone, so no row comes back.
const ACQUIRE: &str = "INSERT INTO blok_locks (lock_key, token, owner, acquired_at_ms, expires_at_ms)
    VALUES ($1, $2, $3, $4, $5)
    ON CONFLICT (lock_key) DO UPDATE SET
        token = CASE WHEN blok_locks.owner = excluded.owner THEN blok_locks.token ELSE excluded.token END,
        owner = excluded.owner,
        acquired_at_ms = excluded.acquired_at_ms,
        expires_at_ms = excluded.expires_at_ms
    WHERE blok_locks.expires_at_ms <= excluded.acquired_at_ms OR blok_locks.owner = excluded.owner
    RETURNING token, expires_at_ms";

const HOLDER: &str = "SELECT expires_at_ms FROM blok_locks WHERE lock_key = $1";

/// Input `{key, ttlMs?}`; output `{acquired, token, expiresAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Takes a lease lock by key on the project database (one holder at a time; a run-out lease is taken over).",
            "input": { "type": "object", "additionalProperties": false, "required": ["key"],
                "properties": {
                    "key": { "type": "string", "description": "What the lock guards, like \"payout:${request.body.merchant}\"." },
                    "ttlMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS, "default": 30_000,
                        "description": "How long the lease lasts unless released first." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["acquired", "token", "expiresAt"],
                "properties": {
                    "acquired": { "type": "boolean" },
                    "token": { "type": ["string", "null"], "description": "Releases the lock; null when not acquired." },
                    "expiresAt": { "type": "string", "description": "When the lease ends: this one, or the holder's when not acquired." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The key is blank or longer than 512 characters, or ttlMs is out of range." }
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
    Box::pin(acquire(input, ctx, now))
}

async fn acquire(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let key = key(input, ctx)?;
    let ttl = bounded(input, "ttlMs", (1, MAX_MS), Some(30_000), ctx)?;
    let db = database(ctx, ID)?;
    let until = now.saturating_add(ttl);
    let take = statement(
        ACQUIRE,
        vec![
            json!(key),
            json!(token(ctx)?),
            json!(owner(ctx)),
            json!(now),
            json!(until),
        ],
    );
    let done = db.run(&[take, statement(HOLDER, vec![json!(key)])]).await?;
    if let Some(row) = first_row(&done, 0) {
        let expires = cell(row, "expires_at_ms").unwrap_or(until);
        let token = row.get("token").cloned().unwrap_or(Value::Null);
        return Ok(json!({ "acquired": true, "token": token, "expiresAt": iso_ms(expires) }));
    }
    let held = first_row(&done, 1).and_then(|row| cell(row, "expires_at_ms"));
    Ok(json!({ "acquired": false, "token": null, "expiresAt": iso_ms(held.unwrap_or(now)) }))
}
