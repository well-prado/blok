//! `counter/incr@1`: adds to a counter by key, atomically, and answers its new value: orders per
//! customer today, sends per campaign. With `windowMs` the counter starts again at 0 in each
//! window (aligned to 1970, so `86400000` is a UTC day) and `resetAt` says when this one ends.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{
    INVALID, MAX_MS, bounded, cell, database, db_node, first_row, iso_ms, key, nullable, statement,
};

pub const ID: &str = "counter/incr@1";

/// The most one call adds or takes away.
const MAX_BY: i64 = 1_000_000_000;

const INCR: &str = "INSERT INTO blok_counters (counter_key, window_start_ms, total, expires_at_ms)
    VALUES ($1, $2, $3, CAST($4 AS BIGINT))
    ON CONFLICT (counter_key, window_start_ms) DO UPDATE SET total = blok_counters.total + excluded.total
    RETURNING total";

/// Input `{key, by?, windowMs?}`; output `{value, resetAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Adds to a counter by key on the project database, atomically, optionally per time window, and answers its new value.",
            "input": { "type": "object", "additionalProperties": false, "required": ["key"],
                "properties": {
                    "key": { "type": "string" },
                    "by": { "type": "integer", "minimum": -MAX_BY, "maximum": MAX_BY, "default": 1,
                        "description": "What to add; negative takes away." },
                    "windowMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS,
                        "description": "Count per window of this length (aligned to 1970); one count for good when absent." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value", "resetAt"],
                "properties": {
                    "value": { "type": "integer" },
                    "resetAt": { "type": ["string", "null"], "description": "When this window ends; null without a window." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The key is blank or longer than 512 characters, or by or windowMs is out of range." }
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
    Box::pin(incr(input, ctx, now))
}

async fn incr(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let key = key(input, ctx)?;
    let by = bounded(input, "by", (-MAX_BY, MAX_BY), Some(1), ctx)?;
    let window = match input.get("windowMs").filter(|v| !v.is_null()) {
        Some(_) => Some(bounded(input, "windowMs", (1, MAX_MS), None, ctx)?),
        None => None,
    };
    let start = window.map_or(0, |w| now - now.rem_euclid(w));
    let ends = window.map(|w| start.saturating_add(w));
    let db = database(ctx, ID)?;
    let params = vec![json!(key), json!(start), json!(by), nullable(ends)];
    let done = db.run(&[statement(INCR, params)]).await?;
    let value = first_row(&done, 0)
        .and_then(|row| cell(row, "total"))
        .unwrap_or(by);
    Ok(json!({ "value": value, "resetAt": ends.map(iso_ms) }))
}
