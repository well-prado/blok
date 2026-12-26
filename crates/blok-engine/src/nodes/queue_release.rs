//! `queue/release@1`: a worker gives back a job it claimed (`queue/claim@1`), at once or after
//! `delay`, with the `error` it met. The job keeps its place in the order; its next claim counts one
//! attempt more.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract, parse_duration_ms};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, database, db_node, nullable, statement};

pub const ID: &str = "queue/release@1";

const RELEASE: &str = "UPDATE blok_dispatch
    SET status = 'pending', claimed_by = NULL, lease_until_ms = NULL,
        run_after_ms = CAST($3 AS BIGINT), last_error_json = COALESCE(CAST($4 AS TEXT), last_error_json)
    WHERE id = $1 AND claimed_by = $2 AND status = 'claimed'";

/// Input `{id, worker, delay?, error?}`; output `{released}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Gives back a job a worker claimed, to be claimed again at once or after a delay.",
            "input": { "type": "object", "additionalProperties": false, "required": ["id", "worker"],
                "properties": {
                    "id": { "type": "string", "description": "The job's id." },
                    "worker": { "type": "string", "description": "Who claimed it." },
                    "delay": { "type": "string", "description": "Like \"30s\": not claimed again before it." },
                    "error": { "description": "Why, kept with the job." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["released"],
                "properties": {
                    "released": { "type": "boolean", "description": "False when the job was no longer this worker's." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The id or the worker is blank, or delay is not a duration." }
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
    Box::pin(release(input, ctx, now))
}

async fn release(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str).unwrap_or_default();
    let (id, worker) = (name("id"), name("worker"));
    if id.is_empty() || worker.is_empty() {
        return Err(ctx.fail(INVALID, "\"id\" and \"worker\" must not be blank."));
    }
    let delay = input.get("delay").and_then(Value::as_str);
    let wait = delay
        .map(parse_duration_ms)
        .transpose()
        .map_err(|why| ctx.fail(INVALID, why))?;
    let due = wait.map(|ms| now.saturating_add(crate::stdlib_db::now(ms)));
    let error = input.get("error").filter(|v| !v.is_null());
    let params = vec![
        json!(id),
        json!(worker),
        nullable(due),
        json!(error.map(Value::to_string)),
    ];
    let done = database(ctx, ID)?
        .run(&[statement(RELEASE, params)])
        .await?;
    let released = done.first().is_some_and(|r| r.rows_affected > 0);
    // The job's id does not say its queue.
    if released && due.is_none() {
        crate::wake::wakeups().wake_queues();
    }
    Ok(json!({ "released": released }))
}
