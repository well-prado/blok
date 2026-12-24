//! `queue/renew@1`: a worker's heartbeat for a job it claimed (`queue/claim@1`): the lease runs
//! `leaseMs` from now. `renewed: false` means the job is no longer this worker's (its lease ran out
//! and another has it, or it was removed): the worker stops.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, MAX_MS, bounded, database, db_node, iso_ms, statement};

pub const ID: &str = "queue/renew@1";

const RENEW: &str = "UPDATE blok_dispatch SET lease_until_ms = $3
    WHERE id = $1 AND claimed_by = $2 AND status = 'claimed'";

/// Input `{id, worker, leaseMs?}`; output `{renewed, leaseUntil}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Extends the lease of a job a worker claimed; renewed false tells the worker the job is no longer its own.",
            "input": { "type": "object", "additionalProperties": false, "required": ["id", "worker"],
                "properties": {
                    "id": { "type": "string", "description": "The job's id." },
                    "worker": { "type": "string", "description": "Who claimed it." },
                    "leaseMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS, "default": 60_000 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["renewed", "leaseUntil"],
                "properties": {
                    "renewed": { "type": "boolean" },
                    "leaseUntil": { "type": ["string", "null"] }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The id or the worker is blank, or leaseMs is out of range." }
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
    Box::pin(renew(input, ctx, now))
}

async fn renew(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str).unwrap_or_default();
    let (id, worker) = (name("id"), name("worker"));
    if id.is_empty() || worker.is_empty() {
        return Err(ctx.fail(INVALID, "\"id\" and \"worker\" must not be blank."));
    }
    let lease_ms = bounded(input, "leaseMs", (1, MAX_MS), Some(60_000), ctx)?;
    let until = now.saturating_add(lease_ms);
    let params = vec![json!(id), json!(worker), json!(until)];
    let done = database(ctx, ID)?.run(&[statement(RENEW, params)]).await?;
    let renewed = done.first().is_some_and(|r| r.rows_affected > 0);
    Ok(json!({ "renewed": renewed, "leaseUntil": renewed.then(|| iso_ms(until)) }))
}
