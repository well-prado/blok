//! `stream/append-batch@1`: appends many records to a stream in one transaction (CLOUD-9), so a
//! producer pays one commit for the batch instead of one per record. Each record names its
//! partition as `stream/append@1` does and each partition keeps the batch's order. Ids default to
//! the calling step and the record's place in the batch, so a replay of the step appends nothing
//! twice. The batch is all or nothing.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use super::stream_append::{MAX_VALUE_BYTES, valid_name};
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, MAX_KEY, database, db_node, owner, token};
use crate::streams::{Append, append_batch};

pub const ID: &str = "stream/append-batch@1";

/// The most records one call takes: they share one transaction, which holds the partitions'
/// heads until it commits.
const MAX_RECORDS: usize = 10_000;

/// Input `{stream, records: [{value, key?, partition?, id?}]}`; output `{stream, appended,
/// duplicates}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Appends up to 10,000 records to a stream on the project database in one transaction, in order per partition; use it instead of stream/append@1 in a loop.",
            "input": { "type": "object", "additionalProperties": false, "required": ["stream", "records"],
                "properties": {
                    "stream": { "type": "string", "description": "The stream's name (letters, digits, -, _ and .)." },
                    "records": { "type": "array", "maxItems": MAX_RECORDS,
                        "description": "The records, in order: all are appended or none.",
                        "items": { "type": "object", "additionalProperties": false, "required": ["value"],
                            "properties": {
                                "value": { "description": "The record: any JSON value, up to 1 MiB." },
                                "key": { "type": "string", "description": "Records of one key go to one partition, in order; compaction keeps the newest of each key." },
                                "partition": { "type": "integer", "minimum": 0, "maximum": 255, "description": "The partition, instead of the key's." },
                                "id": { "type": "string", "description": "The record's id: an id already in the stream appends nothing. The calling step and the record's place in the batch when absent." }
                            } } }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["stream", "appended", "duplicates"],
                "properties": {
                    "stream": { "type": "string" },
                    "appended": { "type": "integer", "description": "Records written." },
                    "duplicates": { "type": "integer", "description": "Records left out because their id was already in the stream, or earlier in the batch." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The stream name or a key is invalid, a value is over 1 MiB, a partition is not one of the stream's, or there are over 10,000 records." }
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
    Box::pin(append_records(input, ctx, now))
}

async fn append_records(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let stream = input.get("stream").and_then(Value::as_str);
    let stream = stream.map(str::trim).unwrap_or_default();
    if !valid_name(stream) {
        let why = format!("\"{stream}\" cannot be a stream name. Use letters, digits, -, _ and .");
        return Err(ctx.fail(INVALID, why));
    }
    let records = input.get("records").and_then(Value::as_array);
    let records = records.map(Vec::as_slice).unwrap_or_default();
    if records.len() > MAX_RECORDS {
        let why = format!("\"records\" holds more than {MAX_RECORDS} records.");
        return Err(ctx.fail(INVALID, why));
    }
    if records.is_empty() {
        return Ok(json!({ "stream": stream, "appended": 0, "duplicates": 0 }));
    }
    let base = match owner(ctx) {
        Some(step) => step,
        None => token(ctx)?,
    };
    let ids: Vec<String> = records
        .iter()
        .enumerate()
        .map(|(n, r)| text(r, "id").map_or_else(|| format!("{base}:{n}"), ToOwned::to_owned))
        .collect();
    let now_ms = u64::try_from(now).unwrap_or(0);
    let mut batch = Vec::with_capacity(records.len());
    for (n, (record, id)) in records.iter().zip(&ids).enumerate() {
        let one = read_record(stream, record, id, now_ms);
        batch.push(one.map_err(|why| ctx.fail(INVALID, format!("\"records.{n}\": {why}")))?);
    }
    let db = database(ctx, ID)?;
    let appended = append_batch(db.as_ref(), stream, &batch, now_ms)
        .await
        .map_err(|e| {
            if e.code == INVALID {
                ctx.fail(INVALID, e.message)
            } else {
                e
            }
        })?;
    // As in `stream/append@1`: inside a `transaction` block the poll, or NOTIFY, finds them.
    if appended > 0 {
        crate::wake::wakeups().wake_streams();
    }
    let duplicates = (batch.len() as u64).saturating_sub(appended);
    Ok(json!({ "stream": stream, "appended": appended, "duplicates": duplicates }))
}

/// A record's non-blank text field.
fn text<'a>(record: &'a Value, field: &str) -> Option<&'a str> {
    let text = record.get(field).and_then(Value::as_str).map(str::trim);
    text.filter(|t| !t.is_empty())
}

fn read_record<'a>(
    stream: &'a str,
    record: &'a Value,
    id: &'a str,
    now_ms: u64,
) -> Result<Append<'a>, String> {
    let key = record.get("key").and_then(Value::as_str).map(str::trim);
    if key.is_some_and(|k| k.is_empty() || k.chars().count() > MAX_KEY) {
        return Err(format!("\"key\" must hold 1 to {MAX_KEY} characters."));
    }
    let value = record.get("value").unwrap_or(&Value::Null);
    if value.to_string().len() > MAX_VALUE_BYTES {
        return Err("\"value\" is over 1 MiB.".to_owned());
    }
    let partition = record.get("partition").and_then(Value::as_u64);
    Ok(Append {
        stream,
        id,
        key,
        partition: partition.and_then(|p| u32::try_from(p).ok()),
        value,
        now_ms,
    })
}
