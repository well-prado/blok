//! `realtime/publish@1`: tells a realtime channel that something happened (ADR 0064), through the
//! project database: inside a `transaction` block the message goes out when the block commits,
//! and never when it rolls back. It reaches the subscribers of `/ws|sse/<channel>` and the live
//! routes on that channel, on every replica. Nothing is stored: a subscriber that was away reads
//! the database, not the message.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::kv::KvOp;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, database, db_node};

pub const ID: &str = "realtime/publish@1";

/// Input `{channel, payload?}` or `{channels, payload?}`; output `{published}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Sends a message to realtime channels on every replica, once the step's transaction commits: open pages get it, and live routes on the channel look again.",
            "input": { "type": "object", "additionalProperties": false,
                "properties": {
                    "channel": { "type": ["string", "null"], "description": "The channel (run:42)." },
                    "channels": { "type": ["array", "null"], "maxItems": 100, "items": { "type": "string" }, "description": "Several channels, instead of or beside channel." },
                    "payload": { "description": "The message: any JSON, up to 256 KiB. Leave it out to say only that something changed." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["published"],
                "properties": { "published": { "type": "integer", "description": "How many channels it was sent to." } } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "No channel was given, a channel is empty or over 512 bytes, or the payload is over 256 KiB." }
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
    Box::pin(publish(input, ctx, now))
}

async fn publish(input: &Value, ctx: &NodeContext, _now: i64) -> Result<Value, BlokError> {
    let one = input.get("channel").and_then(Value::as_str);
    let many = input.get("channels").and_then(Value::as_array);
    let mut channels: Vec<&str> = one.into_iter().collect();
    for channel in many.into_iter().flatten().filter_map(Value::as_str) {
        if !channels.contains(&channel) {
            channels.push(channel);
        }
    }
    if channels.is_empty() && many.is_none() {
        return Err(ctx.fail(INVALID, "Give \"channel\" or \"channels\"."));
    }
    let payload = input.get("payload").cloned().unwrap_or(Value::Null);
    for channel in &channels {
        let op = KvOp::Publish {
            channel: (*channel).to_owned(),
            payload: payload.clone(),
        };
        op.check().map_err(|e| ctx.fail(INVALID, e.message))?;
    }
    let db = database(ctx, ID)?;
    for channel in &channels {
        db.publish(channel, &payload).await?;
    }
    Ok(json!({ "published": channels.len() }))
}
