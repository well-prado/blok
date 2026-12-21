//! `queue/enqueue@1`: the system node that puts a job on a queue through the project database
//! (`ctx.sql`), so inside a `transaction` block the job commits or rolls back with the rest. A job
//! may wait (`delay` or `runAt`), and its id defaults to the calling step, so a replay of that
//! step never enqueues twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract, parse_duration_ms, parse_rfc3339_ms};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{Clock, NodeHandler, SqlStatement};
use crate::run_trace::next_worker_id;

pub const ID: &str = "queue/enqueue@1";

// A null parameter binds as text on Postgres, so the nullable columns are cast.
const INSERT: &str = "INSERT INTO blok_dispatch
    (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms, run_after_ms,
     priority, expires_at_ms, max_attempts)
    VALUES ($1, $2, $3, 'pending', NULL, NULL, 0, $4, CAST($5 AS BIGINT),
     $6, CAST($7 AS BIGINT), CAST($8 AS BIGINT))
    ON CONFLICT (id) DO NOTHING";

/// Input `{queue, payload?, id?, delay? | runAt?, priority?, ttl?, maxAttempts?}`; output
/// `{jobId, enqueued}`, `enqueued` false when a job with that id was already there. `priority`
/// (0 to 9, higher first), `ttl` and `maxAttempts` are read by a queue whose trigger sets
/// `deadLetter` (ADR 0051).
pub fn contract() -> NodeContract {
    let text = || JsonSchema::kind("string");
    let bounded = |min: i32, max: i32| {
        let mut schema = JsonSchema::kind("integer");
        schema.minimum = Some(f64::from(min));
        schema.maximum = Some(f64::from(max));
        schema
    };
    let input = JsonSchema::object(
        BTreeMap::from([
            ("queue".to_owned(), text()),
            ("payload".to_owned(), JsonSchema::any()),
            ("id".to_owned(), text()),
            ("delay".to_owned(), text()),
            ("runAt".to_owned(), text()),
            ("priority".to_owned(), bounded(0, 9)),
            ("ttl".to_owned(), text()),
            ("maxAttempts".to_owned(), bounded(1, 1_000)),
        ]),
        vec!["queue".to_owned()],
    )
    .closed();
    let output = JsonSchema::object(
        BTreeMap::from([
            ("jobId".to_owned(), text()),
            ("enqueued".to_owned(), JsonSchema::kind("boolean")),
        ]),
        vec!["jobId".to_owned(), "enqueued".to_owned()],
    )
    .closed();
    let mut contract = NodeContract::new(ID, input, output);
    contract.effects = vec!["db".to_owned()];
    contract
}

/// Registered when the engine lends the project database (`ctx.sql`).
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    deps.sql.as_ref()?;
    Some(Arc::new(EnqueueNode {
        contract: contract(),
        clock: Arc::clone(&deps.clock),
    }))
}

struct EnqueueNode {
    contract: NodeContract,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl NodeHandler for EnqueueNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let bad = |msg: String| BlokError::invalid_input(msg, ID);
        let text = |field: &str| input.get(field).and_then(Value::as_str);
        let queue = text("queue").map(str::trim).unwrap_or_default();
        if queue.is_empty() {
            return Err(bad("\"queue\" names no queue.".to_owned()));
        }
        let now = self.clock.now_ms();
        let run_after = match (text("delay"), text("runAt")) {
            (Some(_), Some(_)) => {
                return Err(bad("Give \"delay\" or \"runAt\", not both.".to_owned()));
            }
            (Some(delay), None) => Some(now.saturating_add(parse_duration_ms(delay).map_err(bad)?)),
            (None, Some(at)) => Some(parse_rfc3339_ms(at).map_err(bad)?),
            (None, None) => None,
        };
        let expires_at = text("ttl")
            .map(|ttl| parse_duration_ms(ttl).map(|ms| now.saturating_add(ms)))
            .transpose()
            .map_err(bad)?;
        let number = |field: &str| input.get(field).and_then(Value::as_i64);
        let id = match (text("id"), &ctx.run_id, &ctx.step_key) {
            (Some(id), _, _) => id.to_owned(),
            (None, Some(run), Some(step)) => format!("{run}:{step}"),
            _ => format!("job-{}", next_worker_id()),
        };
        let Some(db) = &ctx.sql else {
            let msg = "queue/enqueue@1 needs the project database (serve --db, or dev).";
            return Err(BlokError::invalid_input(msg, ID));
        };
        let payload = input.get("payload").cloned().unwrap_or_else(|| json!({}));
        let statement = SqlStatement {
            sql: INSERT.to_owned(),
            params: vec![
                json!(id),
                json!(queue),
                json!(payload.to_string()),
                json!(now),
                run_after.map_or(Value::Null, |ms| json!(ms)),
                json!(number("priority").unwrap_or(0)),
                expires_at.map_or(Value::Null, |ms| json!(ms)),
                number("maxAttempts").map_or(Value::Null, |n| json!(n)),
            ],
            expect: None,
        };
        let done = db.run(std::slice::from_ref(&statement)).await?;
        let enqueued = done.first().is_some_and(|r| r.rows_affected > 0);
        // A job due now wakes this process's queue workers (CLOUD-36); inside a `transaction`
        // block it is not committed yet, so the claim may miss it and the poll (or, on Postgres,
        // the trigger's NOTIFY at commit) finds it.
        if enqueued && run_after.is_none_or(|ms| ms <= now) {
            crate::wake::wakeups().wake_queues();
        }
        Ok(json!({ "jobId": id, "enqueued": enqueued }))
    }
}
