//! `queue/claim@1`: hands a worker outside the app up to `max` jobs of a fair queue (ADR 0063), each
//! its own for `leaseMs`: the worker renews the lease while it works (`queue/renew@1`) and ends the
//! job with `queue/complete@1` or `queue/release@1`. A worker that dies stops renewing, and the
//! next claim after the lease hands its jobs out again, `attempt` one higher. In a `transaction`
//! block the claim commits with what the app writes about the jobs.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::fair_queue::{FairClaim, FairJob, adopt, claim};
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, MAX_MS, bounded, database, db_node, iso_ms};

pub const ID: &str = "queue/claim@1";

const MAX_JOBS: i64 = 100;

/// Input `{queue, worker, group?, pool?, max?, leaseMs?}`; output `{jobs, expired, more}`.
pub fn contract() -> NodeContract {
    let job = |extra: Value| {
        let mut properties = json!({
            "id": { "type": "string" },
            "group": { "type": "string" },
            "lane": { "type": "string" },
            "key": { "type": ["string", "null"] },
            "payload": {}
        });
        if let (Some(all), Some(extra)) = (properties.as_object_mut(), extra.as_object()) {
            all.extend(extra.clone());
        }
        let required: Vec<&String> = properties
            .as_object()
            .into_iter()
            .flatten()
            .map(|p| p.0)
            .collect();
        json!({ "type": "array", "items": { "type": "object", "additionalProperties": false,
            "required": required, "properties": properties } })
    };
    parse(
        ID,
        json!({
            "description": "Hands up to max jobs of a fair queue to a worker outside the app, each leased to it, in turns between groups, lanes and keys and under their limits.",
            "input": { "type": "object", "additionalProperties": false, "required": ["queue", "worker"],
                "properties": {
                    "queue": { "type": "string" },
                    "worker": { "type": "string", "description": "Who takes the jobs: only the same name renews and ends them." },
                    "group": { "type": "string", "description": "Only this group's jobs; every group's in turns when absent." },
                    "pool": { "type": "string", "description": "Only the jobs queued for this pool (a region, a machine size); those that name none when absent." },
                    "max": { "type": "integer", "minimum": 1, "maximum": MAX_JOBS, "default": 1 },
                    "leaseMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS, "default": 60_000 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["jobs", "expired", "more"],
                "properties": {
                    "jobs": job(json!({
                        "attempt": { "type": "integer", "description": "1 the first time a worker gets it." },
                        "leaseUntil": { "type": "string" }
                    })),
                    "expired": job(json!({})),
                    "more": { "type": "boolean", "description": "There may be more to take right now: claim again." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The queue or the worker is blank, or max or leaseMs is out of range." }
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
    Box::pin(take(input, ctx, now))
}

async fn take(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str);
    let (queue, worker) = (
        name("queue").unwrap_or_default().trim(),
        name("worker").unwrap_or_default().trim(),
    );
    if queue.is_empty() || worker.is_empty() {
        return Err(ctx.fail(INVALID, "\"queue\" and \"worker\" must not be blank."));
    }
    let max = bounded(input, "max", (1, MAX_JOBS), Some(1), ctx)?;
    let lease_ms = bounded(input, "leaseMs", (1, MAX_MS), Some(60_000), ctx)?;
    let db = database(ctx, ID)?;
    let ask = FairClaim {
        queue,
        group: name("group"),
        pool: name("pool").unwrap_or_default(),
        worker,
        max: usize::try_from(max).unwrap_or(1),
        lease_ms,
        now_ms: now,
        expired: true,
    };
    let mut claimed = claim(db.as_ref(), ask).await?;
    if claimed.jobs.is_empty() && !claimed.more && adopt(db.as_ref(), queue, false).await? > 0 {
        claimed = claim(db.as_ref(), ask).await?;
    }
    let until = iso_ms(now.saturating_add(lease_ms));
    let jobs: Vec<Value> = claimed
        .jobs
        .iter()
        .map(|job| {
            let attempt = job.attempt;
            let mut told = told(job);
            told["attempt"] = json!(attempt);
            told["leaseUntil"] = json!(until);
            told
        })
        .collect();
    let expired: Vec<Value> = claimed.expired.iter().map(told).collect();
    Ok(json!({ "jobs": jobs, "expired": expired, "more": claimed.more }))
}

fn told(job: &FairJob) -> Value {
    json!({ "id": job.id, "group": job.group, "lane": job.lane, "key": job.key,
        "payload": job.payload })
}
