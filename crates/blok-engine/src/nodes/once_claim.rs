//! `once/claim@1`: marks a key as done and says whether this is the first time, so a webhook a
//! provider delivers twice is handled once (`"if": "${seen.first}"`). Inside a `transaction`
//! block the mark commits with the work it guards, and a block that rolls back leaves the key
//! free for the next delivery. With `ttlMs` the key can be claimed again once that time passed.
//! The same step claiming again (a retry or replay) is still the first.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{
    INVALID, MAX_MS, bounded, cell, database, db_node, first_row, iso_ms, key, nullable, owner,
    statement,
};

pub const ID: &str = "once/claim@1";

/// A key nobody holds, one whose time ran out, or one this step holds is (re)claimed; any other
/// is left alone and no row comes back. A null parameter binds as text on Postgres: hence CAST.
const CLAIM: &str = "INSERT INTO blok_once (once_key, owner, claimed_at_ms, expires_at_ms)
    VALUES ($1, $2, $3, CAST($4 AS BIGINT))
    ON CONFLICT (once_key) DO UPDATE SET
        claimed_at_ms = CASE WHEN blok_once.owner = excluded.owner
            THEN blok_once.claimed_at_ms ELSE excluded.claimed_at_ms END,
        owner = excluded.owner,
        expires_at_ms = excluded.expires_at_ms
    WHERE blok_once.expires_at_ms <= excluded.claimed_at_ms OR blok_once.owner = excluded.owner
    RETURNING claimed_at_ms, expires_at_ms";

const HELD: &str = "SELECT claimed_at_ms, expires_at_ms FROM blok_once WHERE once_key = $1";

/// Input `{key, ttlMs?}`; output `{first, firstAt, expiresAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Marks a key as processed on the project database and says whether this is the first time (webhook dedupe).",
            "input": { "type": "object", "additionalProperties": false, "required": ["key"],
                "properties": {
                    "key": { "type": "string", "description": "Like \"stripe:${request.body.id}\"." },
                    "ttlMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS,
                        "description": "Forget the key after this long; kept for good when absent." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["first", "firstAt", "expiresAt"],
                "properties": {
                    "first": { "type": "boolean" },
                    "firstAt": { "type": "string", "description": "When the key was claimed." },
                    "expiresAt": { "type": ["string", "null"], "description": "When it may be claimed again; null for never." }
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
    Box::pin(claim(input, ctx, now))
}

async fn claim(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let key = key(input, ctx)?;
    let ttl = match input.get("ttlMs").filter(|v| !v.is_null()) {
        Some(_) => Some(bounded(input, "ttlMs", (1, MAX_MS), None, ctx)?),
        None => None,
    };
    let db = database(ctx, ID)?;
    let until = ttl.map(|ttl| now.saturating_add(ttl));
    let params = vec![json!(key), json!(owner(ctx)), json!(now), nullable(until)];
    let held = statement(HELD, vec![json!(key)]);
    let done = db.run(&[statement(CLAIM, params), held]).await?;
    let first = first_row(&done, 0).is_some();
    let row = first_row(&done, 1);
    let at = row.and_then(|r| cell(r, "claimed_at_ms")).unwrap_or(now);
    let expires = row.and_then(|r| cell(r, "expires_at_ms"));
    Ok(json!({ "first": first, "firstAt": iso_ms(at), "expiresAt": expires.map(iso_ms) }))
}
