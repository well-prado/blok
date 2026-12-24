//! `queue/stats@1`: how many jobs of a fair queue wait, wait for their time and run (ADR 0063), in
//! all and `by` group, lane or key. It counts index entries, never payloads.

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::fair_queue::{parts, slot};
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, cell, database, db_node, statement};

pub const ID: &str = "queue/stats@1";

const MAX_ROWS: usize = 1_000;

/// Input `{queue, group?, lane?, key?, by?}`; output `{queued, delayed, running, rows}`.
pub fn contract() -> NodeContract {
    let n = json!({ "type": "integer" });
    parse(
        ID,
        json!({
            "description": "Counts the jobs of a fair queue that wait, are delayed and run, in all and by group, lane or key.",
            "input": { "type": "object", "additionalProperties": false, "required": ["queue"],
                "properties": {
                    "queue": { "type": "string" },
                    "group": { "type": "string", "description": "Whose jobs: an environment, a tenant (\"\" when absent)." },
                    "lane": { "type": "string", "description": "One of the group's queues." },
                    "key": { "type": "string", "description": "One of the lane's customers." },
                    "by": { "type": "string", "enum": ["group", "lane", "key"], "description": "One row for each, the first 1000 by name." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["queued", "delayed", "running", "rows"],
                "properties": {
                    "queued": n, "delayed": n, "running": n,
                    "rows": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["group", "lane", "key", "queued", "delayed", "running"],
                        "properties": {
                            "group": { "type": "string" },
                            "lane": { "type": ["string", "null"] },
                            "key": { "type": ["string", "null"] },
                            "queued": n, "delayed": n, "running": n
                        } } }
                } },
            "effects": ["db.read"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The queue is blank." }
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
    Box::pin(stats(input, ctx, now))
}

/// Waiting, delayed, running.
type Counts = [i64; 3];

async fn stats(input: &Value, ctx: &NodeContext, _now: i64) -> Result<Value, BlokError> {
    let name = |field: &str| input.get(field).and_then(Value::as_str);
    let queue = name("queue").unwrap_or_default().trim();
    if queue.is_empty() {
        return Err(ctx.fail(INVALID, "\"queue\" names no queue."));
    }
    let mut params = vec![json!(queue)];
    let mut only = String::new();
    if let Some(group) = name("group") {
        params.push(json!(group));
        only = format!("AND grp = ${}", params.len());
    }
    if let Some(lane) = name("lane").or(name("key").map(|_| "")) {
        params.push(json!(slot(lane, name("key"))));
        let at = params.len();
        only = if name("key").is_some() {
            format!("{only} AND slot = ${at}")
        } else {
            // The lane itself, or any key of it.
            params.push(json!(slot(lane, Some(""))));
            let of = at + 1;
            format!("{only} AND (slot = ${at} OR substr(slot, 1, length(${of})) = ${of})")
        };
    }
    let sql = format!(
        "SELECT grp, slot,
            SUM(CASE WHEN status = 'pending' AND run_after_ms IS NULL THEN 1 ELSE 0 END) AS queued,
            SUM(CASE WHEN status = 'pending' AND run_after_ms IS NOT NULL THEN 1 ELSE 0 END) AS delayed,
            SUM(CASE WHEN status = 'claimed' THEN 1 ELSE 0 END) AS running
         FROM blok_dispatch
         WHERE queue = $1 AND grp IS NOT NULL AND status IN ('pending', 'claimed') {only}
         GROUP BY grp, slot"
    );
    let done = database(ctx, ID)?.read(&[statement(&sql, params)]).await?;
    let mut all: Counts = [0; 3];
    let mut by: BTreeMap<(String, Option<String>, Option<String>), Counts> = BTreeMap::new();
    for row in done.first().map(|r| r.rows.as_slice()).unwrap_or_default() {
        let text = |column: &str| row.get(column).and_then(Value::as_str).unwrap_or_default();
        let (lane, key) = parts(text("slot"));
        let place = match name("by") {
            None => None,
            Some("group") => Some((None, None)),
            Some("lane") => Some((Some(lane.to_owned()), None)),
            Some(_) => Some((Some(lane.to_owned()), key.map(ToOwned::to_owned))),
        };
        let counts = ["queued", "delayed", "running"].map(|c| cell(row, c).unwrap_or(0));
        add(&mut all, counts);
        if let Some((lane, key)) = place {
            add(
                by.entry((text("grp").to_owned(), lane, key)).or_default(),
                counts,
            );
        }
    }
    let rows: Vec<Value> = by
        .into_iter()
        .take(MAX_ROWS)
        .map(|((group, lane, key), [queued, delayed, running])| {
            json!({ "group": group, "lane": lane, "key": key,
                "queued": queued, "delayed": delayed, "running": running })
        })
        .collect();
    let [queued, delayed, running] = all;
    Ok(json!({ "queued": queued, "delayed": delayed, "running": running, "rows": rows }))
}

fn add(to: &mut Counts, more: Counts) {
    for (to, more) in to.iter_mut().zip(more) {
        *to += more;
    }
}
