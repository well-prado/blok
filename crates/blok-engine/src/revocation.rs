//! Which key of `ctx.kv` marks a JWT as revoked: written by `jwt/revoke@1`, read by the host's
//! authenticator (`blok_http::RevocationCheck`) on each request a token signs in,
//! and by the connections that stay open.

use std::collections::BTreeMap;

use ring::digest::{SHA256, digest};
use serde_json::Value;

use crate::stdlib::encode;

const PREFIX: &str = "blok:jwt-revoked:";
/// Where `jwt/revoke@1` publishes the key it wrote, for the connections that token holds open on
/// every replica. The hub hands it to them alone: it is no channel a client can join.
pub const REVOKED_CHANNEL: &str = "blok:jwt-revoked";

/// The key of a token with this `jti`.
pub fn revoked_id_key(jwt_id: &str) -> String {
    key("jti", jwt_id)
}

/// The key of a token with these claims: its `jti`'s, or one of its whole payload when it has
/// none, so a token issued without an id can be revoked too.
pub fn revoked_token_key(claims: &BTreeMap<String, Value>) -> String {
    match claims.get("jti").and_then(Value::as_str) {
        Some(jti) if !jti.is_empty() => revoked_id_key(jti),
        _ => key("claims", &serde_json::json!(claims).to_string()),
    }
}

/// Hashed, so a key stays short and names no one.
fn key(kind: &str, text: &str) -> String {
    let hash = digest(&SHA256, format!("{kind}:{text}").as_bytes());
    let hex = encode(hash.as_ref(), "hex").unwrap_or_default();
    format!("{PREFIX}{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claims(value: Value) -> BTreeMap<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_jti_names_the_token_and_the_payload_does_without_one() {
        let with = claims(json!({ "sub": "u1", "jti": "t1" }));
        assert_eq!(revoked_token_key(&with), revoked_id_key("t1"));
        let one = revoked_token_key(&claims(json!({ "sub": "u1", "exp": 1 })));
        let reordered = revoked_token_key(&claims(json!({ "exp": 1, "sub": "u1" })));
        let other = revoked_token_key(&claims(json!({ "sub": "u1", "exp": 2 })));
        assert_eq!(one, reordered);
        assert_ne!(one, other);
    }
}
