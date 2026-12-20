//! `lock/release@1`: frees a lock `lock/acquire@1` took, only with the token it gave. Answers
//! `{released}`: false when the token does not hold the lock (a wrong token, a lock released
//! already, or a lease that ran out, which another run may have taken).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{INVALID, cell, database, db_node, first_row, key, statement};

pub const ID: &str = "lock/release@1";

/// Deletes the lock while this token holds it; a run-out lease of this token goes too (it guards
/// nothing any more) but does not count as released.
const RELEASE: &str =
    "DELETE FROM blok_locks WHERE lock_key = $1 AND token = $2 RETURNING expires_at_ms";

/// Input `{key, token}`; output `{released}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Releases a lease lock lock/acquire@1 took, only with its token.",
            "input": { "type": "object", "additionalProperties": false, "required": ["key", "token"],
                "properties": {
                    "key": { "type": "string" },
                    "token": { "type": "string", "description": "The token lock/acquire@1 answered." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["released"],
                "properties": {
                    "released": { "type": "boolean", "description": "False when this token did not hold the lock (any more)." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "The key is blank or longer than 512 characters." }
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
    let key = key(input, ctx)?;
    let token = input
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let db = database(ctx, ID)?;
    let done = db
        .run(&[statement(RELEASE, vec![json!(key), json!(token)])])
        .await?;
    let held = first_row(&done, 0)
        .and_then(|row| cell(row, "expires_at_ms"))
        .is_some_and(|until| until > now);
    Ok(json!({ "released": held }))
}
