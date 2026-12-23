//! Production JWT `Authenticator` (ADR 0030).
//!
//! - HS256 with a current secret plus previous ones kept for verification only, so a secret
//!   rotates without logging anyone out. A token's `kid` picks the secret; a token without one
//!   (issued before ADR 0030) is tried against each.
//! - RS256 and ES256 against a JWKS URL ([`JwksCache`]), for logins issued by an external
//!   provider. A key is bound to its algorithm, so an HS256 token "signed" with a public key never
//!   verifies.
//! - Every token carries `exp`; `nbf`, `iat`, `iss`, `aud` and a maximum age are checked against
//!   an injected `Clock`, with the leeway of [`JwtPolicy`].
//! - Standard claims (`sub`, `tenant_id`/`tenantId`, `roles`, `scope`/`scopes`) map to `Principal`.

mod jwks;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_domain::Principal;
use blok_engine::{Clock, SystemClock};
use serde_json::{Map, Value, json};

pub use jwks::{
    JWKS_COOLDOWN_MS, JWKS_MAX_BYTES, JWKS_MAX_KEYS, JWKS_TTL_MS, JwksCache, JwksFetcher,
};

use crate::handler::{Authenticator, HttpRequest, parse_cookie_header};
use crate::sign_in::REFUSED_EXPIRED;
use crate::signature::{constant_time_eq, header_first, hmac_sha256, sign_hmac_hex};

/// Longest compact token read; a longer one is refused before any decoding.
const MAX_TOKEN_LEN: usize = 8 * 1024;
const MAX_KID_LEN: usize = 256;

/// The signing algorithms accepted. Anything else (`none`, `HS512`, `PS256`, ...) is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Alg {
    Hs256,
    Rs256,
    Es256,
}

/// Claim checks beyond the signature. `Default` is strict: no leeway, no `iss`, `aud` or age
/// check; `blokctl serve` sets a 30 s leeway (`BLOK_JWT_LEEWAY_SECONDS`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JwtPolicy {
    /// Seconds of clock skew tolerated on `exp`, `nbf` and `iat`.
    pub leeway_secs: u64,
    /// Required `iss` claim.
    pub issuer: Option<String>,
    /// Required `aud` claim: the string itself, or one entry of an array.
    pub audience: Option<String>,
    /// Oldest `iat` accepted, in seconds. When set, a token without `iat` is refused.
    pub max_age_secs: Option<u64>,
}

struct HsKey {
    kid: String,
    secret: Vec<u8>,
}

impl HsKey {
    fn new(secret: Vec<u8>) -> Self {
        Self {
            kid: hs256_kid(&secret),
            secret,
        }
    }
}

/// The `kid` of an HS256 secret: 16 hex characters of `HMAC-SHA256(secret, "blok-kid")`. Issuers
/// holding the secret (`@blok/auth`) derive it with no configuration, and it tells an attacker
/// nothing a token signed with the secret does not.
pub fn hs256_kid(secret: &[u8]) -> String {
    sign_hmac_hex(secret, b"blok-kid")[..16].to_owned()
}

/// A compact JWS, split and decoded. Nothing in it is trusted until its signature verifies.
struct Compact<'a> {
    alg: Alg,
    kid: Option<String>,
    signing_input: &'a str,
    signature: Vec<u8>,
    claims: Map<String, Value>,
}

impl<'a> Compact<'a> {
    fn parse(token: &'a str) -> Option<Self> {
        if token.len() > MAX_TOKEN_LEN {
            return None;
        }
        let (signing_input, sig_b64) = token.rsplit_once('.')?;
        let (header_b64, payload_b64) = signing_input.split_once('.')?;
        if payload_b64.contains('.') {
            return None;
        }
        let header = decode_json(header_b64)?;
        // RFC 7515 §4.1.11: an extension this verifier does not understand must not be ignored.
        if header.contains_key("crit") {
            return None;
        }
        let alg = match header.get("alg")?.as_str()? {
            "HS256" => Alg::Hs256,
            "RS256" => Alg::Rs256,
            "ES256" => Alg::Es256,
            _ => return None,
        };
        let kid = match header.get("kid") {
            None => None,
            Some(Value::String(kid)) if kid.len() <= MAX_KID_LEN => Some(kid.clone()),
            Some(_) => return None,
        };
        Some(Self {
            alg,
            kid,
            signing_input,
            signature: B64URL.decode(sig_b64).ok()?,
            claims: decode_json(payload_b64)?,
        })
    }
}

fn decode_json(b64: &str) -> Option<Map<String, Value>> {
    serde_json::from_slice(&B64URL.decode(b64).ok()?).ok()
}

/// JWT authenticator reading `Authorization: Bearer`, signed `X-API-Key` headers and HTTP-only
/// session cookies (`session-id`, `blok_session`, or custom names).
pub struct JwtAuthenticator {
    hs_keys: Vec<HsKey>,
    jwks: Option<Arc<JwksCache>>,
    policy: JwtPolicy,
    clock: Arc<dyn Clock>,
    cookie_names: Vec<String>,
}

/// Its name before ADR 0030, when only HS256 was accepted.
pub type JwtHs256Authenticator = JwtAuthenticator;

impl std::fmt::Debug for JwtAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kids: Vec<&str> = self.hs_keys.iter().map(|k| k.kid.as_str()).collect();
        f.debug_struct("JwtAuthenticator")
            .field("hs256_kids", &kids)
            .field("jwks", &self.jwks)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl JwtAuthenticator {
    /// Verifies HS256 tokens with `secret`, the one tokens are signed with (an empty one
    /// verifies nothing).
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            hs_keys: Vec::new(),
            jwks: None,
            policy: JwtPolicy::default(),
            clock: Arc::new(SystemClock),
            cookie_names: vec!["session-id".to_owned(), "blok_session".to_owned()],
        }
        .with_previous_secrets([secret])
    }

    /// Also verifies tokens signed with these retired secrets, so rotating the secret logs no one
    /// out. They verify only; nothing signs with them.
    pub fn with_previous_secrets<I, S>(mut self, secrets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Vec<u8>>,
    {
        let secrets = secrets.into_iter().map(Into::into);
        self.hs_keys
            .extend(secrets.filter(|s| !s.is_empty()).map(HsKey::new));
        self
    }

    /// Verifies RS256 and ES256 tokens with the keys of `jwks`.
    pub fn with_jwks(mut self, jwks: Arc<JwksCache>) -> Self {
        self.jwks = Some(jwks);
        self
    }

    pub fn with_policy(mut self, policy: JwtPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_cookie_names(mut self, names: Vec<String>) -> Self {
        self.cookie_names = names;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Verifies an HS256 token (`header.payload.signature`) without I/O and extracts its
    /// `Principal`. RS256 and ES256 tokens need [`Self::verify`], which may fetch the JWKS.
    pub fn verify_token(&self, token: &str) -> Option<Principal> {
        let jwt = self.parse_checked(token)?;
        if jwt.alg == Alg::Hs256 && self.hs256_ok(&jwt) {
            principal(jwt.claims)
        } else {
            None
        }
    }

    /// Verifies a token of any accepted algorithm and extracts its `Principal`.
    pub async fn verify(&self, token: &str) -> Option<Principal> {
        let jwt = self.parse_checked(token)?;
        let verified = match (jwt.alg, &self.jwks) {
            (Alg::Hs256, _) => self.hs256_ok(&jwt),
            (alg, Some(jwks)) => {
                let input = jwt.signing_input.as_bytes();
                jwks.verify(alg, jwt.kid.as_deref(), input, &jwt.signature)
                    .await
            }
            (_, None) => false,
        };
        if verified {
            principal(jwt.claims)
        } else {
            None
        }
    }

    /// Parses `token` and checks its claims first: a refusal costs no signature or key fetch.
    fn parse_checked<'a>(&self, token: &'a str) -> Option<Compact<'a>> {
        let jwt = Compact::parse(token)?;
        self.claims_ok(&jwt.claims).then_some(jwt)
    }

    fn hs256_ok(&self, jwt: &Compact<'_>) -> bool {
        let input = jwt.signing_input.as_bytes();
        let signed_by =
            |key: &HsKey| constant_time_eq(&hmac_sha256(&key.secret, &[], input), &jwt.signature);
        let named = jwt.kid.as_deref();
        match named.and_then(|kid| self.hs_keys.iter().find(|k| k.kid == kid)) {
            Some(key) => signed_by(key),
            // No `kid`, or one another issuer chose: try each secret (a handful at most).
            None => self.hs_keys.iter().any(signed_by),
        }
    }

    fn claims_ok(&self, claims: &Map<String, Value>) -> bool {
        self.claims_problem(claims).is_none()
    }

    /// Why these claims sign no one in, whoever signed them.
    #[allow(clippy::cast_precision_loss)]
    fn claims_problem(&self, claims: &Map<String, Value>) -> Option<&'static str> {
        let (Ok(Some(exp)), Ok(nbf), Ok(iat)) = (
            timestamp(claims, "exp"),
            timestamp(claims, "nbf"),
            timestamp(claims, "iat"),
        ) else {
            return Some("its exp, nbf or iat is missing or not a number");
        };
        let now = (self.clock.now_ms() as f64) / 1_000.0;
        let leeway = self.policy.leeway_secs as f64;
        let too_old = |max_age: u64| iat.is_none_or(|iat| now - iat > max_age as f64 + leeway);
        if now >= exp + leeway {
            return Some(REFUSED_EXPIRED);
        }
        if nbf.is_some_and(|nbf| now + leeway < nbf) || iat.is_some_and(|iat| iat > now + leeway) {
            return Some("it is from the future (check the clocks)");
        }
        if self.policy.max_age_secs.is_some_and(too_old) {
            return Some("it is older than BLOK_JWT_MAX_AGE_SECONDS");
        }
        let issuer = claims.get("iss").and_then(Value::as_str);
        if (self.policy.issuer.as_deref()).is_some_and(|iss| issuer != Some(iss)) {
            return Some("its iss is not BLOK_JWT_ISSUER");
        }
        let wrong_audience = (self.policy.audience.as_deref())
            .is_some_and(|aud| !audience_has(claims.get("aud"), aud));
        wrong_audience.then_some("its aud is not BLOK_JWT_AUDIENCE")
    }

    /// Why `token` signs no one in; `None` when it does.
    async fn token_problem(&self, token: &str) -> Option<&'static str> {
        let Some(jwt) = Compact::parse(token) else {
            return Some("it is not a JWT this server reads");
        };
        if let Some(why) = self.claims_problem(&jwt.claims) {
            return Some(why);
        }
        if self.verify(token).await.is_some() {
            return None;
        }
        Some(match (jwt.alg, &self.jwks) {
            (Alg::Hs256, _) if self.hs256_ok(&jwt) => "it has no sub",
            (Alg::Hs256, _) => {
                "it is signed with a key that is neither BLOK_JWT_SECRET nor in BLOK_JWT_PREVIOUS_SECRETS"
            }
            (_, None) => "it is signed with RS256 or ES256 and BLOK_JWT_JWKS_URL is not set",
            (_, Some(_)) => {
                "its signature or sub did not check out with the keys of BLOK_JWT_JWKS_URL"
            }
        })
    }
}

/// `Ok(None)` when absent; `Err(())` when present but not a finite number (fail closed).
fn timestamp(claims: &Map<String, Value>, name: &str) -> Result<Option<f64>, ()> {
    claims
        .get(name)
        .map(|v| v.as_f64().filter(|t| t.is_finite()).ok_or(()))
        .transpose()
}

fn audience_has(aud: Option<&Value>, wanted: &str) -> bool {
    match aud {
        Some(Value::String(aud)) => aud == wanted,
        Some(Value::Array(list)) => list.iter().any(|a| a.as_str() == Some(wanted)),
        _ => false,
    }
}

fn principal(claims: Map<String, Value>) -> Option<Principal> {
    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let tenant_id = claims
        .get("tenant_id")
        .or_else(|| claims.get("tenantId"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let roles = extract_string_list(claims.get("roles"));
    let scopes = extract_scopes(&claims);
    let claims: BTreeMap<String, Value> = claims.into_iter().collect();
    Some(Principal {
        subject,
        tenant_id,
        roles,
        scopes,
        claims,
    })
}

#[async_trait]
impl Authenticator for JwtAuthenticator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        // A bearer token decides alone: one that fails never falls back to the cookie, so a
        // request carrying one is never signed in by the browser's ambient credential (the
        // cross-site write guard leaves such a request alone).
        if let Some(token) = crate::handler::bearer_token(req) {
            return self.verify(token).await;
        }
        if let Some(api_key) = header_first(&req.headers, "x-api-key")
            && let Some(p) = self.verify(api_key.trim()).await
        {
            return Some(p);
        }
        if let Some(raw_cookie) = header_first(&req.headers, "cookie") {
            let cookies = parse_cookie_header(raw_cookie);
            for name in &self.cookie_names {
                if let Some(tok) = cookies.get(name)
                    && let Some(p) = self.verify(tok).await
                {
                    return Some(p);
                }
            }
        }
        None
    }

    async fn refusal(&self, req: &HttpRequest) -> Option<&'static str> {
        if let Some(token) = crate::handler::bearer_token(req) {
            return self.token_problem(token).await;
        }
        let cookies = parse_cookie_header(header_first(&req.headers, "cookie")?);
        let token = self.cookie_names.iter().find_map(|n| cookies.get(n))?;
        self.token_problem(token).await
    }
}

/// Signs `payload` as a compact HS256 JWT carrying the secret's `kid` (tests and local token
/// tooling). A payload without `exp` gets one an hour ahead: every token must expire.
pub fn sign_jwt_hs256(secret: &[u8], payload: &Value) -> String {
    let mut payload = payload.clone();
    if let Some(claims) = payload.as_object_mut()
        && !claims.contains_key("exp")
    {
        claims.insert(
            "exp".to_owned(),
            json!(SystemClock.now_ms() / 1_000 + 3_600),
        );
    }
    let header = json!({ "alg": "HS256", "typ": "JWT", "kid": hs256_kid(secret) });
    let signing_input = format!(
        "{}.{}",
        B64URL.encode(header.to_string()),
        B64URL.encode(payload.to_string())
    );
    let sig_b64 = B64URL.encode(hmac_sha256(secret, &[], signing_input.as_bytes()));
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
