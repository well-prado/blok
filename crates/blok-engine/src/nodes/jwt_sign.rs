//! `jwt/sign@1`: a JSON Web Token (RFC 7519) for a session, an API client or a service-to-service
//! call, always with an expiry (`expiresIn` seconds). The key comes from the `key` connection:
//! `privateKey` (PEM, PKCS#8: an RSA key signs RS256, a P-256 key ES256; `BEGIN RSA PRIVATE KEY`
//! is read too) or else `secret` (HS256, its text as the key). Its `kid` field, when set, goes
//! in the header so `jwt/verify@1` (or another service's JWKS) picks the key after a rotation.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::rand::SystemRandom;
use ring::signature::{self as sig, EcdsaKeyPair, RsaKeyPair};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text};
use crate::stdlib_tokens::{b64url, field, hmac_b64url, missing, now_s, now_schema};

pub const ID: &str = "jwt/sign@1";

/// Input `{claims?, subject?, issuer?, audience?, expiresIn, notBefore?, jwtId?, typ?, kid?, now?}` and
/// connection `key`; output `{token, algorithm, issuedAt, expiresAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Signs a JWT (HS256, RS256 or ES256 by the `key` connection's key) with a mandatory expiry.",
            "input": { "type": "object", "additionalProperties": false, "required": ["expiresIn"],
                "properties": {
                    "claims": { "type": "object", "description": "Your own claims (role, tenant); the registered ones below win." },
                    "subject": { "type": "string", "description": "sub" },
                    "issuer": { "type": "string", "description": "iss" },
                    "audience": { "type": ["string", "array"], "items": { "type": "string" }, "description": "aud" },
                    "expiresIn": { "type": "integer", "minimum": 1, "maximum": 31_536_000, "description": "Seconds until exp." },
                    "notBefore": { "type": "integer", "minimum": 0, "description": "Seconds from now until nbf." },
                    "jwtId": { "type": "string", "description": "jti (from crypto/random@1, to revoke it later)." },
                    "typ": { "type": "string", "minLength": 1, "maxLength": 100, "default": "JWT", "description": "The header's typ, which says what kind of token it is (at+jwt)." },
                    "kid": { "type": "string", "minLength": 1, "maxLength": 200, "description": "The header's kid; without it, the connection's." },
                    "now": now_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["token", "algorithm", "issuedAt", "expiresAt"],
                "properties": {
                    "token": { "type": "string" },
                    "algorithm": { "type": "string", "enum": ["HS256", "RS256", "ES256"] },
                    "issuedAt": { "type": "integer", "description": "iat, unix seconds." },
                    "expiresAt": { "type": "integer", "description": "exp, unix seconds." }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has neither `privateKey` nor `secret`.",
                "key_invalid": "`privateKey` is not a PKCS#8 (or PKCS#1 RSA) PEM of an RSA or P-256 key."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// The key a token is signed with.
enum Signer {
    Hmac(String),
    Rsa(RsaKeyPair),
    Ec(EcdsaKeyPair),
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let signer = signer(call)?;
    let algorithm = match signer {
        Signer::Hmac(_) => "HS256",
        Signer::Rsa(_) => "RS256",
        Signer::Ec(_) => "ES256",
    };
    let mut header = json!({ "alg": algorithm, "typ": opt_text(input, "typ").unwrap_or("JWT") });
    if let Some(kid) = opt_text(input, "kid").or_else(|| field(call, "kid")) {
        header["kid"] = json!(kid);
    }
    let now = now_s(input, call);
    let exp = now.saturating_add(int(input, "expiresIn", 1));
    let claims = claims(input, now, exp);
    let signing_input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(Value::Object(claims).to_string().as_bytes())
    );
    let signature = sign(&signer, signing_input.as_bytes())?;
    Ok(json!({
        "token": format!("{signing_input}.{signature}"),
        "algorithm": algorithm, "issuedAt": now, "expiresAt": exp
    }))
}

/// The input's claims with the registered ones set on top.
fn claims(input: &Value, now: i64, exp: i64) -> Map<String, Value> {
    let mut claims = input
        .get("claims")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (claim, key) in [("sub", "subject"), ("iss", "issuer"), ("jti", "jwtId")] {
        if let Some(value) = opt_text(input, key) {
            claims.insert(claim.to_owned(), json!(value));
        }
    }
    if let Some(aud) = input.get("audience") {
        claims.insert("aud".to_owned(), aud.clone());
    }
    if let Some(nbf) = input.get("notBefore").and_then(Value::as_i64) {
        claims.insert("nbf".to_owned(), json!(now.saturating_add(nbf)));
    }
    claims.insert("iat".to_owned(), json!(now));
    claims.insert("exp".to_owned(), json!(exp));
    claims
}

fn signer(call: &Call<'_>) -> Result<Signer, BlokError> {
    let invalid = || {
        call.fail(
            "key_invalid",
            "`privateKey` must be a PKCS#8 PEM (BEGIN PRIVATE KEY) of an RSA or P-256 key.",
        )
    };
    let Some(pem_text) = field(call, "privateKey") else {
        let secret = field(call, "secret").ok_or_else(|| missing(call, "secret"))?;
        return Ok(Signer::Hmac(secret.to_owned()));
    };
    let (label, der) = pem(pem_text).ok_or_else(invalid)?;
    let rng = SystemRandom::new();
    match label.as_str() {
        "PRIVATE KEY" => {
            EcdsaKeyPair::from_pkcs8(&sig::ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
                .map(Signer::Ec)
                .or_else(|_| RsaKeyPair::from_pkcs8(&der).map(Signer::Rsa))
                .map_err(|_| invalid())
        }
        "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der)
            .map(Signer::Rsa)
            .map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

fn sign(signer: &Signer, message: &[u8]) -> Result<String, BlokError> {
    let failed = || BlokError::unexpected("signing the token failed", ID);
    let rng = SystemRandom::new();
    match signer {
        Signer::Hmac(secret) => Ok(hmac_b64url(secret.as_bytes(), message)),
        Signer::Rsa(pair) => {
            let mut out = vec![0_u8; pair.public().modulus_len()];
            pair.sign(&sig::RSA_PKCS1_SHA256, &rng, message, &mut out)
                .map_err(|_| failed())?;
            Ok(b64url(&out))
        }
        Signer::Ec(pair) => pair
            .sign(&rng, message)
            .map(|s| b64url(s.as_ref()))
            .map_err(|_| failed()),
    }
}

/// A PEM block's label and bytes (a `\n` written as two characters, as some secret stores
/// keep it, is read as a line break).
pub(crate) fn pem(text: &str) -> Option<(String, Vec<u8>)> {
    let text = text.replace("\\n", "\n");
    let start = text.find("-----BEGIN ")?;
    let rest = text.get(start + 11..)?;
    let (label, rest) = rest.split_once("-----")?;
    let end = rest.find("-----END ")?;
    let body: String = rest
        .get(..end)?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    crate::stdlib_tokens::b64_decode(&body).map(|der| (label.to_owned(), der))
}
