//! JWKS keys for RS256 and ES256 tokens issued by an external provider (ADR 0030).
//!
//! The document is fetched through a host-supplied [`JwksFetcher`] (blok-http does no I/O) and
//! kept as at most [`JWKS_MAX_KEYS`] usable signing keys. It is fetched again:
//! - when older than [`JWKS_TTL_MS`]: one request refetches while the others keep verifying with
//!   the keys held, so a key the provider withdrew stops verifying within the TTL;
//! - when a token names a `kid` the set lacks (the provider rotated): requests wait for the fetch
//!   in flight, and at most one fetch starts per [`JWKS_COOLDOWN_MS`], so a storm of made-up
//!   `kid`s costs the provider one request per cooldown.
//!
//! A failed fetch keeps the keys already held and is reported through [`JwksFetcher::failed`].

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_engine::Clock;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey,
};
use serde_json::Value;

use super::Alg;

/// Age after which the key set is fetched again.
pub const JWKS_TTL_MS: u64 = 10 * 60 * 1_000;
/// Shortest time between two fetches started by unknown `kid`s or failures.
pub const JWKS_COOLDOWN_MS: u64 = 30 * 1_000;
/// Most keys kept from one document.
pub const JWKS_MAX_KEYS: usize = 16;
/// Largest document parsed.
pub const JWKS_MAX_BYTES: usize = 64 * 1024;

/// Fetches the JWKS document; the host supplies it (`blokctl serve`: an HTTPS client).
#[async_trait]
pub trait JwksFetcher: Send + Sync {
    /// The document (`{"keys": [...]}`) at `url`.
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;

    /// Told when a fetch fails or yields no usable key; the cache keeps the keys it had.
    fn failed(&self, _url: &str, _reason: &str) {}
}

enum VerifyingKey {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    /// Uncompressed SEC1 point: `0x04 || x || y`.
    P256(Vec<u8>),
}

struct Jwk {
    kid: Option<String>,
    key: VerifyingKey,
}

impl Jwk {
    /// A key serves exactly one algorithm, whatever the token's header claims.
    fn alg(&self) -> Alg {
        match self.key {
            VerifyingKey::Rsa { .. } => Alg::Rs256,
            VerifyingKey::P256(_) => Alg::Es256,
        }
    }

    fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        match &self.key {
            VerifyingKey::Rsa { n, e } => RsaPublicKeyComponents { n, e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, msg, sig)
                .is_ok(),
            VerifyingKey::P256(point) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
                .verify(msg, sig)
                .is_ok(),
        }
    }
}

#[derive(Default)]
struct KeySet {
    keys: Vec<Jwk>,
    fetched_ms: Option<u64>,
}

impl KeySet {
    /// `None` when no key fits `alg` and `kid`; otherwise whether one of them verifies `sig`.
    fn check(&self, alg: Alg, kid: Option<&str>, msg: &[u8], sig: &[u8]) -> Option<bool> {
        let mut fitting = self
            .keys
            .iter()
            .filter(|k| k.alg() == alg && kid.is_none_or(|kid| k.kid.as_deref() == Some(kid)))
            .peekable();
        fitting.peek()?;
        Some(fitting.any(|k| k.verify(msg, sig)))
    }

    fn fresh_at(&self, now_ms: u64) -> bool {
        self.fetched_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < JWKS_TTL_MS)
    }
}

#[derive(Default)]
struct State {
    keys: Arc<KeySet>,
    /// When the last fetch ended, whatever its outcome.
    last_attempt_ms: Option<u64>,
}

/// The cached keys of one JWKS URL.
pub struct JwksCache {
    url: String,
    fetcher: Arc<dyn JwksFetcher>,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    /// Held while a fetch runs: one fetch at a time.
    gate: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for JwksCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksCache")
            .field("url", &self.url)
            .field("keys", &self.key_count())
            .finish_non_exhaustive()
    }
}

impl JwksCache {
    /// Keys are fetched on the first RS256 or ES256 token.
    pub fn new(
        url: impl Into<String>,
        fetcher: Arc<dyn JwksFetcher>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            url: url.into(),
            fetcher,
            clock,
            state: Mutex::new(State::default()),
            gate: tokio::sync::Mutex::new(()),
        }
    }

    /// Usable keys held now.
    pub fn key_count(&self) -> usize {
        self.keys().keys.len()
    }

    pub(crate) async fn verify(&self, alg: Alg, kid: Option<&str>, msg: &[u8], sig: &[u8]) -> bool {
        let keys = self.keys();
        match keys.check(alg, kid, msg, sig) {
            Some(ok) if keys.fresh_at(self.clock.now_ms()) => return ok,
            // Stale: the request that takes the gate refetches; the others answer with these keys.
            Some(ok) => match self.gate.try_lock() {
                Ok(gate) => self.refresh(gate).await,
                Err(_) => return ok,
            },
            None if self.cooling_down() => return false,
            None => self.refresh(self.gate.lock().await).await,
        }
        self.keys().check(alg, kid, msg, sig).unwrap_or(false)
    }

    /// Fetches the document, unless a fetch ended within the cooldown (perhaps the one this
    /// request waited for).
    async fn refresh(&self, _gate: tokio::sync::MutexGuard<'_, ()>) {
        if self.cooling_down() {
            return;
        }
        let outcome = match self.fetcher.fetch(&self.url).await {
            Ok(body) => parse_jwks(&body),
            Err(err) => Err(err),
        };
        let now_ms = self.clock.now_ms();
        let failure = {
            let mut state = self.lock_state();
            state.last_attempt_ms = Some(now_ms);
            match outcome {
                Ok(keys) => {
                    let fetched_ms = Some(now_ms);
                    state.keys = Arc::new(KeySet { keys, fetched_ms });
                    None
                }
                Err(reason) => Some(reason),
            }
        };
        if let Some(reason) = failure {
            self.fetcher.failed(&self.url, &reason);
        }
    }

    fn cooling_down(&self) -> bool {
        let now_ms = self.clock.now_ms();
        self.lock_state()
            .last_attempt_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < JWKS_COOLDOWN_MS)
    }

    fn keys(&self) -> Arc<KeySet> {
        Arc::clone(&self.lock_state().keys)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn parse_jwks(body: &[u8]) -> Result<Vec<Jwk>, String> {
    if body.len() > JWKS_MAX_BYTES {
        return Err(format!("the document is over {JWKS_MAX_BYTES} bytes"));
    }
    let doc: Value =
        serde_json::from_slice(body).map_err(|e| format!("the document is not JSON: {e}"))?;
    let listed = doc
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("the document has no \"keys\" array")?;
    let keys: Vec<Jwk> = listed
        .iter()
        .filter_map(parse_jwk)
        .take(JWKS_MAX_KEYS)
        .collect();
    if keys.is_empty() {
        return Err("the document has no usable RS256 or ES256 signing key".to_owned());
    }
    Ok(keys)
}

/// An RSA key of at least 2048 bits or a P-256 key, meant for signatures; anything else is
/// skipped.
fn parse_jwk(jwk: &Value) -> Option<Jwk> {
    let field = |name: &str| jwk.get(name).and_then(Value::as_str);
    let bytes = |name: &str| field(name).and_then(|v| B64URL.decode(v).ok());
    if field("use").is_some_and(|u| u != "sig") {
        return None;
    }
    let key = match (field("kty")?, field("alg")) {
        ("RSA", None | Some("RS256")) => {
            let n = without_leading_zeros(bytes("n")?);
            let e = without_leading_zeros(bytes("e")?);
            (n.len() >= 256).then_some(VerifyingKey::Rsa { n, e })?
        }
        ("EC", None | Some("ES256")) if field("crv") == Some("P-256") => {
            let (x, y) = (bytes("x")?, bytes("y")?);
            (x.len() == 32 && y.len() == 32)
                .then(|| VerifyingKey::P256([&[4][..], &x, &y].concat()))?
        }
        _ => return None,
    };
    let kid = match jwk.get("kid") {
        None => None,
        Some(Value::String(kid)) => Some(kid.clone()),
        Some(_) => return None,
    };
    Some(Jwk { kid, key })
}

fn without_leading_zeros(mut bytes: Vec<u8>) -> Vec<u8> {
    let zeros = bytes.iter().take_while(|b| **b == 0).count();
    bytes.drain(..zeros);
    bytes
}
