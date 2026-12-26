//! `queue/limit@1`: how many jobs of a fair queue run at once (ADR 0063), for the whole queue, one
//! `group`, one `lane` of it or one `key` of a lane, by the fields the input names. `total` caps
//! that level and `each` is what every child of it gets when it has no `total` of its own. The next
//! claim on any replica reads it: no restart. `total: 0` pauses; what already runs goes on.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::fair_queue::{is_name, slot};
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{
    INVALID, MAX_MS, bounded, cell, database, db_node, first_row, nullable, statement,
};

pub const ID: &str = "queue/limit@1";

/// The levels of `blok_queue_limits`.
const QUEUE: i64 = 0;
const GROUP: i64 = 1;
const LANE: i64 = 2;
const KEY: i64 = 3;

const MAX_LIMIT: i64 = 1_000_000_000;

/// `$5` and `$7` say whether `total` and `each` were given; one left out stays as it was.
const SET: &str =
    "INSERT INTO blok_queue_limits (queue, level, grp, slot, total, each, expires_at_ms)
    VALUES ($1, $2, $3, $4, CAST($6 AS BIGINT), CAST($8 AS BIGINT), CAST($9 AS BIGINT))
    ON CONFLICT (queue, level, grp, slot) DO UPDATE SET
        total = CASE WHEN $5 = 1 THEN excluded.total ELSE blok_queue_limits.total END,
        each = CASE WHEN $7 = 1 THEN excluded.each ELSE blok_queue_limits.each END,
        expires_at_ms = excluded.expires_at_ms
    RETURNING total, each";

/// A level with no limit left needs no row; the queue's own says that it is fair.
const TIDY: &str = "DELETE FROM blok_queue_limits WHERE queue = $1 AND level = $2 AND grp = $3
    AND slot = $4 AND level > 0 AND total IS NULL AND each IS NULL";

/// Input `{queue, group?, lane?, key?, total?, each?, ttlMs?}`; output `{total, each}`.
pub fn contract() -> NodeContract {
    let limit = |what: &str| json!({ "type": ["integer", "null"], "minimum": 0, "maximum": MAX_LIMIT, "description": what });
    parse(
        ID,
        json!({
            "description": "Sets how many jobs of a fair queue run at once: of the queue, a group, a lane or a key. It holds from the next claim on, on every replica.",
            "input": { "type": "object", "additionalProperties": false, "required": ["queue"],
                "properties": {
                    "queue": { "type": "string" },
                    "group": { "type": "string", "description": "Whose jobs: an environment, a tenant (\"\" when absent)." },
                    "lane": { "type": "string", "description": "One of the group's queues." },
                    "key": { "type": "string", "description": "One of the lane's customers." },
                    "total": limit("Jobs running at once at this level; 0 pauses it, null removes the limit, absent leaves it as it is."),
                    "each": limit("The total of every child with none of its own: of a queue its groups, of a group its lanes, of a lane its keys."),
                    "ttlMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS, "description": "The limit goes away by itself after this long." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["total", "each"],
                "properties": {
                    "total": { "type": ["integer", "null"] },
                    "each": { "type": ["integer", "null"] }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The queue is blank, a name is too long, a limit is out of range, or a key is given an each." }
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
    Box::pin(set(input, ctx, now))
}

async fn set(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str);
    let bad = |why: &str| ctx.fail(INVALID, why.to_owned());
    let queue = name("queue").unwrap_or_default().trim();
    if queue.is_empty() {
        return Err(bad("\"queue\" names no queue."));
    }
    let (group, lane, key) = (name("group"), name("lane"), name("key"));
    if ![group, lane, key].into_iter().flatten().all(is_name) {
        return Err(bad(
            "\"group\", \"lane\" and \"key\" are names of at most 512 characters.",
        ));
    }
    let level = match (group, lane, key) {
        (_, _, Some(_)) => KEY,
        (_, Some(_), None) => LANE,
        (Some(_), None, None) => GROUP,
        (None, None, None) => QUEUE,
    };
    if level == KEY && input.get("each").is_some_and(|v| !v.is_null()) {
        return Err(bad("A key has nothing below it for \"each\" to hold."));
    }
    let limit = |field: &str| -> Result<(i64, Option<i64>), BlokError> {
        match input.get(field) {
            None => Ok((0, None)),
            Some(Value::Null) => Ok((1, None)),
            Some(_) => bounded(input, field, (0, MAX_LIMIT), None, ctx).map(|n| (1, Some(n))),
        }
    };
    let ((set_total, total), (set_each, each)) = (limit("total")?, limit("each")?);
    let until = match input.get("ttlMs").filter(|v| !v.is_null()) {
        Some(_) => Some(now.saturating_add(bounded(input, "ttlMs", (1, MAX_MS), None, ctx)?)),
        None => None,
    };
    let place = vec![
        json!(queue),
        json!(level),
        json!(group.unwrap_or_default()),
        json!(slot(lane.unwrap_or_default(), key)),
    ];
    let mut params = place.clone();
    params.extend([
        json!(set_total),
        nullable(total),
        json!(set_each),
        nullable(each),
        nullable(until),
    ]);
    let done = database(ctx, ID)?
        .run(&[statement(SET, params), statement(TIDY, place)])
        .await?;
    let row = first_row(&done, 0);
    let now_is = |column: &str| row.and_then(|row| cell(row, column));
    // A waiting worker may find something to take now.
    crate::wake::wakeups().wake_queue(queue);
    Ok(json!({ "total": now_is("total"), "each": now_is("each") }))
}
