//! `queue/remove@1`: takes a job off its queue by its id, whoever holds it (a cancelled run). A
//! worker that had it learns so at its next `queue/renew@1`. Its id may be queued again.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, database, db_node, first_row, statement};

pub const ID: &str = "queue/remove@1";

const REMOVE: &str = "DELETE FROM blok_dispatch WHERE id = $1 AND status IN ('pending', 'claimed')
    RETURNING claimed_by";

/// Input `{id}`; output `{removed, worker}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Takes a job off its queue by its id, waiting or claimed; a worker that had it learns so at its next renewal.",
            "input": { "type": "object", "additionalProperties": false, "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "The job's id." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["removed", "worker"],
                "properties": {
                    "removed": { "type": "boolean", "description": "False when no job with that id waits or runs." },
                    "worker": { "type": ["string", "null"], "description": "Who had claimed it." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The id is blank." }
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
    Box::pin(remove(input, ctx, now))
}

async fn remove(input: &Value, ctx: &NodeContext, _now: i64) -> Result<Value, BlokError> {
    let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
    if id.is_empty() {
        return Err(ctx.fail(INVALID, "\"id\" must not be blank."));
    }
    let done = database(ctx, ID)?
        .run(&[statement(REMOVE, vec![json!(id)])])
        .await?;
    let row = first_row(&done, 0);
    let worker = row.and_then(|row| row.get("claimed_by"));
    Ok(json!({ "removed": row.is_some(), "worker": worker }))
}
