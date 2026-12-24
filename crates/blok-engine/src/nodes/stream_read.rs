//! `stream/read@1`: the records of a stream after an offset, for a route that shows or follows one
//! (ADR 0064). It only reads: no consumer group, no offset moved. Its records have the `id` and
//! `data` of a live route's events, so `"events": "${log.records}"` streams them.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use super::stream_append::valid_name;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, database, db_node};
use crate::streams::{StreamRecord, fetch};

pub const ID: &str = "stream/read@1";

const LIMIT: u32 = 100;

/// Input `{stream, partition?, after?, limit?}`; output `{records, cursor}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads the records of a stream after an offset, in order, without a consumer group: what a live route sends on.",
            "input": { "type": "object", "additionalProperties": false, "required": ["stream"],
                "properties": {
                    "stream": { "type": "string", "description": "The stream's name." },
                    "partition": { "type": "integer", "minimum": 0, "maximum": 255, "description": "The partition (0 when absent)." },
                    "after": { "type": ["integer", "string", "null"], "description": "Records after this offset, as cursor gave it; from the first one kept when absent, null or empty." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "At most so many (100 when absent)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["records", "cursor"],
                "properties": {
                    "records": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["id", "data", "partition", "offset", "recordId", "key", "appendedAtMs"],
                        "properties": {
                            "id": { "type": "string", "description": "The offset as text: a live route's event id." },
                            "data": { "description": "The record's value." },
                            "partition": { "type": "integer" },
                            "offset": { "type": "integer" },
                            "recordId": { "type": "string" },
                            "key": { "type": ["string", "null"] },
                            "appendedAtMs": { "type": "integer" }
                        } } },
                    "cursor": { "type": ["string", "null"], "description": "The last record's offset, or after again when nothing came since: pass it as after next time." }
                } },
            "effects": ["db.read"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The stream name is invalid, or after is not an offset." }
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
    Box::pin(read(input, ctx, now))
}

async fn read(input: &Value, ctx: &NodeContext, _now: i64) -> Result<Value, BlokError> {
    let stream = input["stream"].as_str().unwrap_or_default().trim();
    if !valid_name(stream) {
        let why = format!("\"{stream}\" cannot be a stream name. Use letters, digits, -, _ and .");
        return Err(ctx.fail(INVALID, why));
    }
    let after = match input.get("after") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => Some(offset(ctx, text.trim())?),
        Some(other) => Some(offset(ctx, &other.to_string())?),
    };
    let small = |field: &str| {
        let n = input.get(field).and_then(Value::as_u64);
        n.and_then(|n| u32::try_from(n).ok())
    };
    let place = (stream, small("partition").unwrap_or(0));
    let limit = small("limit").unwrap_or(LIMIT);
    // A `db.read` node's gateway runs everything read-only.
    let db = database(ctx, ID)?;
    let from = after.map_or(0, |after| after + 1);
    let found = fetch(db.as_ref(), place, from, limit).await?;
    let last = found.last().map(|r| r.offset).or(after);
    let records: Vec<Value> = found.iter().map(row).collect();
    Ok(json!({ "records": records, "cursor": last.map(|n| n.to_string()) }))
}

fn offset(ctx: &NodeContext, text: &str) -> Result<u64, BlokError> {
    let known = text.parse().ok().filter(|n| i64::try_from(*n).is_ok());
    known.ok_or_else(|| ctx.fail(INVALID, format!("\"{text}\" is not an offset.")))
}

fn row(r: &StreamRecord) -> Value {
    json!({
        "id": r.offset.to_string(), "data": r.value, "partition": r.partition,
        "offset": r.offset, "recordId": r.id, "key": r.key, "appendedAtMs": r.appended_at_ms,
    })
}
