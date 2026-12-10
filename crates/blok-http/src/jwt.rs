//! Production HS256 JWT `Authenticator` using constant-time HMAC-SHA256 verification.
//!
//! Validates `alg == "HS256"`, signature in constant time, optional `exp` / `nbf` timestamps
//! against an injected `Clock`, and maps standard claims (`sub`, `tenant_id`/`tenantId`,
//! `roles`, `scope`/`scopes`) into `blok_domain::Principal`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_domain::Principal;
use blok_engine::{Clock, SystemClock};
use serde_json::{Map, Value, json};

use crate::handler::{Authenticator, HttpRequest, parse_cookie_header};
use crate::signature::{constant_time_eq, header_first, hmac_sha256};

/// Constant-time HS256 JWT authenticator supporting `Authorization: Bearer`, HTTP-only session
/// cookies (`session-id`, `blok_session`, or custom names), and signed `X-API-Key` headers.
pub struct JwtHs256Authenticator {
    secret: Vec<u8>,
    clock: Arc<dyn Clock>,
    cookie_names: Vec<String>,
}

impl std::fmt::Debug for JwtHs256Authenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtHs256Authenticator")
            .field("secret_len", &self.secret.len())
            .finish_non_exhaustive()
    }
}

impl JwtHs256Authenticator {
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: secret.into(),
            clock: Arc::new(SystemClock),
            cookie_names: vec!["session-id".to_owned(), "blok_session".to_owned()],
        }
    }

    pub fn with_cookie_names(mut self, names: Vec<String>) -> Self {
        self.cookie_names = names;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Verifies a raw JWT string (`header.payload.signature`) and extracts its `Principal`.
    #[allow(clippy::cast_precision_loss)]
    pub fn verify_token(&self, token: &str) -> Option<Principal> {
        if self.secret.is_empty() {
            return None;
        }
        let mut parts = token.split('.');
        let header_b64 = parts.next()?;
        let payload_b64 = parts.next()?;
        let sig_b64 = parts.next()?;
        if parts.next().is_some() {
            return None;
        }

        let header: Value = serde_json::from_slice(&B64URL.decode(header_b64).ok()?).ok()?;
        if header.get("alg").and_then(Value::as_str) != Some("HS256") {
            return None;
        }

        let signing_input = format!("{header_b64}.{payload_b64}");
        let expected_sig = hmac_sha256(&self.secret, &[], signing_input.as_bytes());
        let provided_sig = B64URL.decode(sig_b64).ok()?;
        if !constant_time_eq(&expected_sig, &provided_sig) {
            return None;
        }

        let payload: Map<String, Value> =
            serde_json::from_slice(&B64URL.decode(payload_b64).ok()?).ok()?;
        let now_sec = (self.clock.now_ms() as f64) / 1_000.0;
        if let Some(exp_val) = payload.get("exp") {
            let exp = exp_val.as_f64().filter(|v| v.is_finite())?;
            if now_sec >= exp {
                return None;
            }
        }
        if let Some(nbf_val) = payload.get("nbf") {
            let nbf = nbf_val.as_f64().filter(|v| v.is_finite())?;
            if now_sec < nbf {
                return None;
            }
        }

        let subject = payload
            .get("sub")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let tenant_id = payload
            .get("tenant_id")
            .or_else(|| payload.get("tenantId"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let roles = extract_string_list(payload.get("roles"));
        let scopes = extract_scopes(&payload);
        let claims: BTreeMap<String, Value> = payload.into_iter().collect();

        Some(Principal {
            subject,
            tenant_id,
            roles,
            scopes,
            claims,
        })
    }
}

#[async_trait]
impl Authenticator for JwtHs256Authenticator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        if let Some(header) = header_first(&req.headers, "authorization")
            && let Some((scheme, rest)) = header.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
            && let Some(p) = self.verify_token(rest.trim())
        {
            return Some(p);
        }
        if let Some(api_key) = header_first(&req.headers, "x-api-key")
            && let Some(p) = self.verify_token(api_key.trim())
        {
            return Some(p);
        }
        if let Some(raw_cookie) = header_first(&req.headers, "cookie") {
            let cookies = parse_cookie_header(raw_cookie);
            for name in &self.cookie_names {
                if let Some(tok) = cookies.get(name)
                    && let Some(p) = self.verify_token(tok)
                {
                    return Some(p);
                }
            }
        }
        None
    }
}

/// Signs a JSON payload object as a compact HS256 JWT (for testing and local token tooling).
pub fn sign_jwt_hs256(secret: &[u8], payload: &Value) -> String {
    let header_b64 = B64URL.encode(json!({ "alg": "HS256", "typ": "JWT" }).to_string());
    let payload_b64 = B64URL.encode(payload.to_string());
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = hmac_sha256(secret, &[], signing_input.as_bytes());
    let sig_b64 = B64URL.encode(sig);
    format!("{signing_input}.{sig_b64}")
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_scopes(payload: &Map<String, Value>) -> Vec<String> {
    if let Some(arr) = payload.get("scopes").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
    }
    payload
        .get("scope")
        .and_then(Value::as_str)
        .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
        .unwrap_or_default()
}
