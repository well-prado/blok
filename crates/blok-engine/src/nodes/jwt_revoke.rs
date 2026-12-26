//! `jwt/revoke@1`: makes the host refuse a JWT before its `exp` (a deleted API token, a sign-out
//! everywhere). Every route with `auth`, on every replica, answers a revoked token as it answers
//! an expired one, and closes the realtime connections it holds open. The mark lives in `ctx.kv` until the token would have expired.
//!
//! The host looks the mark up only in an app with a workflow that uses this node, so the others
//! pay nothing. A token's own signature is not checked here: pass an id or a token the app
//! stored or verified, never one a stranger sent, who could forge another person's `jti`.

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::kv::{CODE_KV_UNAVAILABLE, KvOp};
use crate::ports::NodeHandler;
use crate::revocation::{REVOKED_CHANNEL, revoked_id_key, revoked_token_key};
use crate::stdlib::{contract as parse, opt_text};
use crate::stdlib_db::{INVALID, db_node};
use crate::stdlib_tokens::b64url_decode;

pub const ID: &str = "jwt/revoke@1";

/// The mark outlives `exp` by the longest clock skew the host may be set to tolerate.
const LEEWAY_S: i64 = 300;

/// Input `{jwtId, expiresAt?}` or `{token}`; output `{revoked}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Revokes a JWT before its exp, by its jti or by the token itself: every route with auth refuses it from then on, on every replica, and its open realtime connections close.",
            "input": { "type": "object", "additionalProperties": false,
                "properties": {
                    "jwtId": { "type": ["string", "null"], "maxLength": 512, "description": "The token's jti (jwt/sign@1's jwtId)." },
                    "expiresAt": { "type": ["integer", "null"], "minimum": 0, "description": "With jwtId: the token's exp, unix seconds, after which the mark is forgotten; kept for good when absent." },
                    "token": { "type": ["string", "null"], "maxLength": 16384, "description": "The token itself, instead of jwtId, for one issued without a jti. One the app stored or verified: its signature is not checked." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["revoked"],
                "properties": { "revoked": { "type": "boolean", "const": true } } },
            "effects": ["kv"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "Neither or both of jwtId and token were given, or token is not a JWT." }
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
    Box::pin(revoke(input, ctx, now))
}

async fn revoke(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let (key, expires_at) = match (text(input, "jwtId"), text(input, "token")) {
        (Some(id), None) => (
            revoked_id_key(id),
            input.get("expiresAt").and_then(Value::as_i64),
        ),
        (None, Some(token)) => {
            let claims =
                claims(token).ok_or_else(|| ctx.fail(INVALID, "\"token\" is not a JWT."))?;
            #[allow(clippy::cast_possible_truncation)] // a time past i64 saturates
            let exp = claims
                .get("exp")
                .and_then(Value::as_f64)
                .map(|t| t.ceil() as i64);
            (revoked_token_key(&claims), exp)
        }
        _ => return Err(ctx.fail(INVALID, "Give either \"jwtId\" or \"token\".")),
    };
    let left = expires_at.map(|exp| {
        exp.saturating_add(LEEWAY_S)
            .saturating_mul(1_000)
            .saturating_sub(now)
    });
    let ttl_ms = match left {
        // Already refused for its age.
        Some(left) if left <= 0 => return Ok(json!({ "revoked": true })),
        Some(left) => u64::try_from(left).ok(),
        None => None,
    };
    let kv = ctx.kv.as_ref().ok_or_else(|| {
        BlokError::new(
            CODE_KV_UNAVAILABLE,
            format!("{ID} needs the project database (serve --db, or dev)."),
            ID,
            blok_domain::ErrorCategory::Dependency,
        )
    })?;
    let (value, payload) = (json!(true), json!(key));
    kv.call(KvOp::Set { key, value, ttl_ms }).await?;
    // The mark is what revokes. A connection that misses this finds the mark within a minute.
    let channel = REVOKED_CHANNEL.to_owned();
    let _ = kv.call(KvOp::Publish { channel, payload }).await;
    Ok(json!({ "revoked": true }))
}

fn text<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    opt_text(input, field).filter(|s| !s.is_empty())
}

/// The payload of a compact JWS, unverified.
fn claims(token: &str) -> Option<BTreeMap<String, Value>> {
    let mut parts = token.trim().split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    serde_json::from_slice(&b64url_decode(payload)?).ok()
}
