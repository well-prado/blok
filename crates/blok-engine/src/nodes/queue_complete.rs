//! `queue/complete@1`: a worker is done with a job it claimed (`queue/claim@1`). The job leaves the
//! queue and its places are free; the same id may be queued again. `completed: false` means the job
//! was no longer this worker's, so what it did may be done by another too.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, database, db_node, statement};

pub const ID: &str = "queue/complete@1";

const COMPLETE: &str =
    "DELETE FROM blok_dispatch WHERE id = $1 AND claimed_by = $2 AND status = 'claimed'";

/// Input `{id, worker}`; output `{completed}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Ends a job a worker claimed: it leaves the queue and frees its places, and its id may be queued again.",
            "input": { "type": "object", "additionalProperties": false, "required": ["id", "worker"],
                "properties": {
                    "id": { "type": "string", "description": "The job's id." },
                    "worker": { "type": "string", "description": "Who claimed it." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["completed"],
                "properties": {
                    "completed": { "type": "boolean", "description": "False when the job was no longer this worker's." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The id or the worker is blank." }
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
    Box::pin(complete(input, ctx, now))
}

async fn complete(input: &Value, ctx: &NodeContext, _now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str).unwrap_or_default();
    let (id, worker) = (name("id"), name("worker"));
    if id.is_empty() || worker.is_empty() {
        return Err(ctx.fail(INVALID, "\"id\" and \"worker\" must not be blank."));
    }
    let done = database(ctx, ID)?
        .run(&[statement(COMPLETE, vec![json!(id), json!(worker)])])
        .await?;
    let completed = done.first().is_some_and(|r| r.rows_affected > 0);
    Ok(json!({ "completed": completed }))
}
