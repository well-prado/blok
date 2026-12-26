//! `ctx.kv` (ADR 0050, BLOK Cloud repository): a key-value store with TTL, atomic counters and
//! publish, lent by the host to nodes whose contract declares `effects: ["kv"]` (`"kv.read"`:
//! reads only), as `ctx.sql` is lent to `db` nodes (ADR 0020). The port lives here; the host's
//! store (`blok-store-sql`) implements it.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use serde_json::Value;

use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome};

/// The effect a contract declares to get `ctx.kv`.
pub const KV_EFFECT: &str = "kv";
pub use blok_domain::KV_READ;
/// The store is not reachable (no database, a lost connection): passing, a durable run retries.
pub const CODE_KV_UNAVAILABLE: &str = "kv_unavailable";
/// A call the store refuses as written: an empty or too long key, a value too large, a TTL of 0.
pub const CODE_KV_INVALID: &str = "kv_invalid";
/// `incr` on a key whose value is not an integer.
pub const CODE_KV_NOT_A_NUMBER: &str = "kv_not_a_number";

/// The longest key or channel, in bytes.
pub const KV_MAX_KEY_BYTES: usize = 512;
/// The largest value, as JSON text.
pub const KV_MAX_VALUE_BYTES: usize = 64 * 1024;
/// The largest published payload, as JSON text. One too big for a Postgres `NOTIFY` (8000 bytes)
/// waits in the database for the other replicas to read it (BLOK-374).
pub const KV_MAX_PUBLISH_BYTES: usize = 256 * 1024;

/// One call of `ctx.kv`.
#[derive(Debug, Clone, PartialEq)]
pub enum KvOp {
    /// The value, or `null` when the key is absent or expired. `fresh` reads the table, never
    /// the process's cache.
    Get { key: String, fresh: bool },
    /// Stores `value`; with `ttl_ms` it expires that many milliseconds from now.
    Set {
        key: String,
        value: Value,
        ttl_ms: Option<u64>,
    },
    /// Removes the key, present or not.
    Del { key: String },
    /// Adds `by` to the integer at `key` (0 when absent or expired) and answers the new value.
    /// `ttl_ms` sets the expiry only when the counter starts, so a window stays fixed.
    Incr {
        key: String,
        by: i64,
        ttl_ms: Option<u64>,
    },
    /// Sends `payload` to the realtime subscribers of `channel` (`/ws/<channel>`,
    /// `/sse/<channel>`) on every replica; answers how many on this replica got it.
    Publish { channel: String, payload: Value },
}

impl KvOp {
    /// Whether the call changes nothing (a `kv.read` node may make it).
    pub fn reads_only(&self) -> bool {
        matches!(self, Self::Get { .. })
    }

    /// Refuses, with `kv_invalid`, a call no store takes: checked before it reaches the store.
    pub fn check(&self) -> Result<(), BlokError> {
        let (name, what) = match self {
            Self::Get { key, .. } | Self::Del { key } => (key, "key"),
            Self::Set { key, value, ttl_ms } => {
                check_ttl(*ttl_ms)?;
                check_size(value, KV_MAX_VALUE_BYTES, "value")?;
                (key, "key")
            }
            Self::Incr { key, ttl_ms, .. } => {
                check_ttl(*ttl_ms)?;
                (key, "key")
            }
            Self::Publish { channel, payload } => {
                check_size(payload, KV_MAX_PUBLISH_BYTES, "published payload")?;
                (channel, "channel")
            }
        };
        if name.is_empty() || name.len() > KV_MAX_KEY_BYTES {
            return Err(invalid(format!(
                "a kv {what} is 1 to {KV_MAX_KEY_BYTES} bytes, not {}",
                name.len()
            )));
        }
        Ok(())
    }
}

fn check_size(value: &Value, max: usize, what: &str) -> Result<(), BlokError> {
    let size = serde_json::to_string(value).map_or(usize::MAX, |s| s.len());
    if size > max {
        return Err(invalid(format!(
            "a kv {what} takes at most {max} bytes of JSON, not {size}"
        )));
    }
    Ok(())
}

fn check_ttl(ttl_ms: Option<u64>) -> Result<(), BlokError> {
    if ttl_ms == Some(0) {
        return Err(invalid("ttlMs is at least 1; leave it out for no expiry"));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> BlokError {
    BlokError::new(CODE_KV_INVALID, message, "kv", ErrorCategory::Validation)
}

/// Port: the host's key-value store.
#[async_trait]
pub trait KvStore: Send + Sync {
    /// Runs one call; answers what it returns (`null` for `set` and `del`).
    async fn call(&self, op: KvOp) -> Result<Value, BlokError>;
}

/// Port: this replica's realtime subscribers (the hub, `blok-server`), where a published payload
/// is delivered. Must not block, and must not forward to other replicas: the store does that.
pub trait KvDeliver: Send + Sync {
    /// Delivers `payload` to `channel`'s subscribers on this replica; answers how many got it.
    fn deliver(&self, channel: &str, payload: Value) -> usize;
}

/// The store for a `kv.read` node: `get` only.
struct ReadOnlyKv(Arc<dyn KvStore>);

#[async_trait]
impl KvStore for ReadOnlyKv {
    async fn call(&self, op: KvOp) -> Result<Value, BlokError> {
        if !op.reads_only() {
            return Err(BlokError::new(
                "capability_denied",
                "A node that declares effects: [\"kv.read\"] only reads ctx.kv; declare [\"kv\"] to write.",
                "kv",
                ErrorCategory::Validation,
            ));
        }
        self.0.call(op).await
    }
}

/// Lends the key-value store to nodes whose contract declares `effects: ["kv"]` (`["kv.read"]`:
/// `get` only); every other node runs without it, so `effects` stays the truth about who uses it.
pub struct KvCapabilityLayer {
    store: Arc<dyn KvStore>,
    read_only: Arc<dyn KvStore>,
}

impl std::fmt::Debug for KvCapabilityLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KvCapabilityLayer").finish_non_exhaustive()
    }
}

impl KvCapabilityLayer {
    pub fn new(store: Arc<dyn KvStore>) -> Self {
        let read_only = Arc::new(ReadOnlyKv(Arc::clone(&store)));
        Self { store, read_only }
    }
}

#[async_trait]
impl StepLayer for KvCapabilityLayer {
    fn applies(&self, req: &StepCall) -> bool {
        let effects = &req.contract.effects;
        effects.iter().any(|e| e == KV_EFFECT || e == KV_READ)
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let effects = &req.handler.contract().effects;
        if effects.iter().any(|e| e == KV_EFFECT) {
            req.kv = Some(Arc::clone(&self.store));
        } else if effects.iter().any(|e| e == KV_READ) {
            req.kv = Some(Arc::clone(&self.read_only));
        }
        next.run(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refuses_empty_keys_long_keys_big_values_and_a_zero_ttl() {
        let code = |op: KvOp| op.check().unwrap_err().code;
        let get = |key: String| KvOp::Get { key, fresh: false };
        assert_eq!(code(get(String::new())), CODE_KV_INVALID);
        assert_eq!(code(get("k".repeat(KV_MAX_KEY_BYTES + 1))), CODE_KV_INVALID);
        let zero = KvOp::Incr {
            key: "a".into(),
            by: 1,
            ttl_ms: Some(0),
        };
        assert_eq!(code(zero), CODE_KV_INVALID);
        let big = KvOp::Set {
            key: "a".into(),
            value: json!("x".repeat(KV_MAX_VALUE_BYTES)),
            ttl_ms: None,
        };
        assert_eq!(code(big), CODE_KV_INVALID);
        let loud = KvOp::Publish {
            channel: "room".into(),
            payload: json!("x".repeat(KV_MAX_PUBLISH_BYTES)),
        };
        assert_eq!(code(loud), CODE_KV_INVALID);
        assert!(get("a".into()).check().is_ok());
    }

    struct Echo;

    #[async_trait]
    impl KvStore for Echo {
        async fn call(&self, _op: KvOp) -> Result<Value, BlokError> {
            Ok(json!("ok"))
        }
    }

    #[tokio::test]
    async fn a_read_only_store_answers_get_and_refuses_writes() {
        let kv = ReadOnlyKv(Arc::new(Echo));
        let get = KvOp::Get {
            key: "a".into(),
            fresh: false,
        };
        assert_eq!(kv.call(get).await.unwrap(), json!("ok"));
        let del = KvOp::Del { key: "a".into() };
        assert_eq!(kv.call(del).await.unwrap_err().code, "capability_denied");
    }

    /// Answers what its node got: `ctx.kv`, and whether that store lets it write.
    struct Probe(blok_domain::NodeContract);

    #[async_trait]
    impl crate::ports::NodeHandler for Probe {
        fn contract(&self) -> &blok_domain::NodeContract {
            &self.0
        }

        async fn run(
            &self,
            _input: Value,
            ctx: &crate::context::NodeContext,
        ) -> Result<Value, BlokError> {
            let Some(kv) = &ctx.kv else {
                return Ok(json!("none"));
            };
            let del = kv.call(KvOp::Del { key: "a".into() }).await;
            Ok(json!(if del.is_ok() { "writes" } else { "reads" }))
        }
    }

    #[tokio::test]
    async fn the_layer_lends_ctx_kv_by_effect() {
        let layers: Vec<Arc<dyn StepLayer>> =
            vec![Arc::new(KvCapabilityLayer::new(Arc::new(Echo)))];
        for (effects, want) in [
            (vec![], "none"),
            (vec!["db"], "none"),
            (vec!["kv"], "writes"),
            (vec![KV_READ], "reads"),
        ] {
            let schema =
                || blok_domain::JsonSchema::object(std::collections::BTreeMap::new(), vec![]);
            let mut contract = blok_domain::NodeContract::new("t/kv@1", schema(), schema());
            contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
            let call = StepCall {
                metrics: Arc::new(crate::ports::NoopSpanSink),
                contract: Arc::new(contract.clone()),
                handler: Arc::new(Probe(contract)),
                input: json!({}),
                options: crate::context::CallOptions::default(),
                log: Arc::new(crate::ports::NoopLogger),
                connections: std::collections::BTreeMap::new(),
                sql: None,
                kv: None,
            };
            let out = Next::new(&layers).run(call).await.unwrap().output;
            assert_eq!(out, json!(want), "effects {effects:?}");
        }
    }
}
