//! `stream/append@1`: appends a record to a stream on the project database (CLOUD-8), at the
//! next offset of its partition: the one `partition` names, else the one its `key` hashes to
//! (so a key's records keep their order), else one its id picks. Inside a `transaction` block
//! the record commits or rolls back with the block. Its id defaults to the calling step, so a
//! replay of the step appends nothing twice. Workflows with a `stream` trigger read it.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, MAX_KEY, database, db_node, owner, token};
use crate::streams::{Append, append};

pub const ID: &str = "stream/append@1";

/// The largest value one record holds, as JSON text: a record is an event, not a file.
pub(crate) const MAX_VALUE_BYTES: usize = 1024 * 1024;

/// Input `{stream, value, key?, partition?, id?}`; output `{stream, partition, offset,
/// recordId, appended}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Appends a record to a stream on the project database, at the next offset of its partition; workflows with a stream trigger run once per record, in order per partition.",
            "input": { "type": "object", "additionalProperties": false, "required": ["stream", "value"],
                "properties": {
                    "stream": { "type": "string", "description": "The stream's name (letters, digits, -, _ and .)." },
                    "value": { "description": "The record: any JSON value, up to 1 MiB." },
                    "key": { "type": "string", "description": "Records of one key go to one partition, in order; compaction keeps the newest of each key." },
                    "partition": { "type": "integer", "minimum": 0, "maximum": 255, "description": "The partition, instead of the key's." },
                    "id": { "type": "string", "description": "The record's id: an id already in the stream appends nothing. The calling step when absent." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["stream", "partition", "offset", "recordId", "appended"],
                "properties": {
                    "stream": { "type": "string" },
                    "partition": { "type": "integer" },
                    "offset": { "type": "integer" },
                    "recordId": { "type": "string" },
                    "appended": { "type": "boolean", "description": "False when a record with this id was already there (where it is is answered)." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The stream name or the key is invalid, the value is over 1 MiB, or the partition is not one of the stream's." }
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
    Box::pin(append_record(input, ctx, now))
}

async fn append_record(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let text = |field: &str| input.get(field).and_then(Value::as_str).map(str::trim);
    let stream = text("stream").unwrap_or_default();
    if !valid_name(stream) {
        let why = format!("\"{stream}\" cannot be a stream name. Use letters, digits, -, _ and .");
        return Err(ctx.fail(INVALID, why));
    }
    let key = text("key");
    if key.is_some_and(|k| k.is_empty() || k.chars().count() > MAX_KEY) {
        return Err(ctx.fail(
            INVALID,
            format!("\"key\" must hold 1 to {MAX_KEY} characters."),
        ));
    }
    let value = input.get("value").cloned().unwrap_or(Value::Null);
    if value.to_string().len() > MAX_VALUE_BYTES {
        return Err(ctx.fail(INVALID, "\"value\" is over 1 MiB."));
    }
    let id = match (text("id").filter(|id| !id.is_empty()), owner(ctx)) {
        (Some(id), _) => id.to_owned(),
        (None, Some(step)) => step,
        (None, None) => token(ctx)?,
    };
    let partition = input
        .get("partition")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok());
    let db = database(ctx, ID)?;
    let request = Append {
        stream,
        id: &id,
        key,
        partition,
        value: &value,
        now_ms: u64::try_from(now).unwrap_or(0),
    };
    let done = append(db.as_ref(), &request).await.map_err(|e| {
        if e.code == INVALID {
            ctx.fail(INVALID, e.message)
        } else {
            e
        }
    })?;
    // A record committed now wakes this process's stream workers; inside a `transaction` block
    // it is not committed yet, and the poll (or, on Postgres, NOTIFY at commit) finds it.
    if done.appended {
        crate::wake::wakeups().wake_streams();
    }
    Ok(json!({
        "stream": stream,
        "partition": done.partition,
        "offset": done.offset,
        "recordId": id,
        "appended": done.appended,
    }))
}

/// A stream or group name: letters, digits, `-`, `_` and `.`, 1 to 200 of them.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}
