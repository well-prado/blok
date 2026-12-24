//! `jwt/verify@1`: whether a JSON Web Token is authentic and current, and its claims. The
//! accepted algorithm follows the `key` connection, never the token alone (no `alg` confusion,
//! no `none`): `secret` (and older ones in `previous`) for HS256; `publicKey` (PEM, SPKI
//! `BEGIN PUBLIC KEY` or `BEGIN RSA PUBLIC KEY`) or `jwks` (a JSON Web Key Set's text, keys
//! picked by the token's `kid`) for RS256 and ES256. A JWKS fetched by URL is not read: keep the
//! set in the connection, or pass the one a step fetched as the input `jwks` (public keys only, so
//! a sign-in provider's rotating keys need no connection; `@blok/auth`'s OIDC sign-in does this).
//!
//! Then `exp` (required unless `requireExp: false`) and `nbf` are checked with `leeway` seconds,
//! and `iss` / `aud` against `issuer` / `audience` when given. Answers `{valid, reason, claims,
//! subject, expiresAt}`, reasons `malformed`, `unsupported_algorithm`, `invalid_signature`,
//! `missing_exp`, `expired`, `not_yet_valid`, `wrong_issuer`, `wrong_audience` and `wrong_type` (the
//! header's `typ` against the input's, RFC 8725 section 3.11).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::signature::{self as sig, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use super::jwt_sign::pem;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};
use crate::stdlib_tokens::{b64url_decode, field, hmac_ok, missing, now_s, now_schema, secrets};

pub const ID: &str = "jwt/verify@1";

/// Input `{token, issuer?, audience?, typ?, leeway?, requireExp?, now?}` and connection `key`;
/// output `{valid, reason, claims, subject, expiresAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Verifies a JWT (HS256 by secret, RS256/ES256 by public key or JWKS) and its exp, nbf, iss and aud; answers its claims.",
            "input": { "type": "object", "additionalProperties": false, "required": ["token"],
                "properties": {
                    "token": { "type": "string", "maxLength": 16384 },
                    "issuer": { "type": "string", "description": "The iss required." },
                    "audience": { "type": "string", "description": "An aud the token must name." },
                    "typ": { "type": "string", "minLength": 1, "maxLength": 100, "description": "The header's typ required (at+jwt), so a token made for something else is refused." },
                    "leeway": { "type": "integer", "minimum": 0, "maximum": 600, "default": 60, "description": "Seconds of clock skew allowed on exp and nbf." },
                    "requireExp": { "type": "boolean", "default": true },
                    "jwks": { "type": "object", "description": "A JSON Web Key Set (public keys) a step fetched, as an OpenID provider's jwks_uri answers it; checked with the connection's keys." },
                    "now": now_schema()
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["valid", "reason", "claims", "subject", "expiresAt"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "reason": { "type": ["string", "null"], "description": "Why not (malformed, unsupported_algorithm, invalid_signature, missing_exp, expired, not_yet_valid, wrong_issuer, wrong_audience, wrong_type); null when valid." },
                    "claims": { "type": ["object", "null"], "description": "The payload, when valid." },
                    "subject": { "type": ["string", "null"], "description": "sub, when valid." },
                    "expiresAt": { "type": ["integer", "null"], "description": "exp, when valid." }
                } },
            "connections": { "key": { "provider": "secret", "optional": true } },
            "errors": ["key_missing", "key_invalid"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has none of `secret`, `publicKey`, `jwks`, and no `jwks` was given.",
                "key_invalid": "`publicKey` is not an RSA or P-256 public key PEM, or `jwks` is not a JSON Web Key (Set)."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let given = input
        .get("jwks")
        .filter(|v| v.is_object())
        .map(Value::to_string);
    if given.is_none()
        && ["secret", "publicKey", "jwks"]
            .iter()
            .all(|f| field(call, f).is_none())
    {
        return Err(missing(call, "secret\" or \"publicKey\" or \"jwks"));
    }
    let token = text(input, "token").trim();
    let Some((header, claims, signing_input, signature)) = split(token) else {
        return Ok(refuse("malformed"));
    };
    let kid = header.get("kid").and_then(Value::as_str);
    let message = signing_input.as_bytes();
    let verified = match header.get("alg").and_then(Value::as_str) {
        Some("HS256") if field(call, "secret").is_some() => {
            secrets(call)?.iter().fold(false, |ok, key| {
                ok | hmac_ok(key.as_bytes(), message, &signature)
            })
        }
        Some(alg @ ("RS256" | "ES256"))
            if field(call, "secret").is_none() || has_public(call) || given.is_some() =>
        {
            public_keys(call, alg, kid, given.as_deref())?
                .iter()
                .any(|k| k.verify(message, &signature))
        }
        _ => return Ok(refuse("unsupported_algorithm")),
    };
    if !verified {
        return Ok(refuse("invalid_signature"));
    }
    if let Some(typ) = opt_text(input, "typ")
        && !same_type(typ, header.get("typ").and_then(Value::as_str))
    {
        return Ok(refuse("wrong_type"));
    }
    if let Some(reason) = check_claims(input, &claims, now_s(input, call)) {
        return Ok(refuse(reason));
    }
    Ok(json!({
        "valid": true, "reason": null,
        "subject": claims.get("sub").and_then(Value::as_str),
        "expiresAt": claims.get("exp").and_then(Value::as_i64),
        "claims": claims,
    }))
}

/// Media types: no case, and `application/` is implied (RFC 7515 section 4.1.9).
fn same_type(want: &str, given: Option<&str>) -> bool {
    let short = |typ: &str| {
        let typ = typ.to_ascii_lowercase();
        typ.strip_prefix("application/")
            .map_or(typ.clone(), ToOwned::to_owned)
    };
    given.is_some_and(|given| short(given) == short(want))
}

fn refuse(reason: &str) -> Value {
    json!({ "valid": false, "reason": reason, "claims": null, "subject": null, "expiresAt": null })
}

fn has_public(call: &Call<'_>) -> bool {
    field(call, "publicKey").is_some() || field(call, "jwks").is_some()
}

/// A token's header, claims, signing input and signature bytes; `None` when malformed.
type Parts<'a> = (Map<String, Value>, Map<String, Value>, &'a str, Vec<u8>);

fn split(token: &str) -> Option<Parts<'_>> {
    let (signing_input, signature) = token.rsplit_once('.')?;
    let (header, payload) = signing_input.split_once('.')?;
    let object = |part: &str| -> Option<Map<String, Value>> {
        serde_json::from_slice::<Value>(&b64url_decode(part)?)
            .ok()?
            .as_object()
            .cloned()
    };
    Some((
        object(header)?,
        object(payload)?,
        signing_input,
        b64url_decode(signature)?,
    ))
}

/// Why the claims are refused at `now`, if they are.
fn check_claims(input: &Value, claims: &Map<String, Value>, now: i64) -> Option<&'static str> {
    let leeway = int(input, "leeway", 60);
    let number = |name: &str| claims.get(name).map(Value::as_i64);
    match number("exp") {
        Some(None) => return Some("malformed"),
        Some(Some(exp)) if now >= exp.saturating_add(leeway) => return Some("expired"),
        None if input.get("requireExp").and_then(Value::as_bool) != Some(false) => {
            return Some("missing_exp");
        }
        _ => {}
    }
    match number("nbf") {
        Some(None) => return Some("malformed"),
        Some(Some(nbf)) if now.saturating_add(leeway) < nbf => return Some("not_yet_valid"),
        _ => {}
    }
    if let Some(issuer) = opt_text(input, "issuer")
        && claims.get("iss").and_then(Value::as_str) != Some(issuer)
    {
        return Some("wrong_issuer");
    }
    let audience = opt_text(input, "audience")?;
    let named = match claims.get("aud") {
        Some(Value::String(aud)) => aud == audience,
        Some(Value::Array(auds)) => auds.iter().any(|a| a.as_str() == Some(audience)),
        _ => false,
    };
    (!named).then_some("wrong_audience")
}

/// A public key a token's signature is checked with.
enum PublicKey {
    /// PKCS#1 `RSAPublicKey` DER.
    Rsa(Vec<u8>),
    RsaParts {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    /// An uncompressed P-256 point.
    Ec(Vec<u8>),
}

impl PublicKey {
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let rsa = &sig::RSA_PKCS1_2048_8192_SHA256;
        match self {
            Self::Rsa(der) => UnparsedPublicKey::new(rsa, der)
                .verify(message, signature)
                .is_ok(),
            Self::RsaParts { n, e } => RsaPublicKeyComponents { n, e }
                .verify(rsa, message, signature)
                .is_ok(),
            Self::Ec(point) => UnparsedPublicKey::new(&sig::ECDSA_P256_SHA256_FIXED, point)
                .verify(message, signature)
                .is_ok(),
        }
    }

    fn is_rsa(&self) -> bool {
        !matches!(self, Self::Ec(_))
    }
}

/// The connection's keys for `alg` (`RS256` or `ES256`), those of the token's `kid` when the
/// JWKS names it.
fn public_keys(
    call: &Call<'_>,
    alg: &str,
    kid: Option<&str>,
    given: Option<&str>,
) -> Result<Vec<PublicKey>, BlokError> {
    let mut keys = Vec::new();
    if let Some(text) = given {
        keys.extend(
            jwks(text, kid)
                .ok_or_else(|| call.fail("key_invalid", "`jwks` is not a JSON Web Key Set."))?,
        );
    }
    if let Some(text) = field(call, "publicKey") {
        keys.push(spki(text).ok_or_else(|| {
            call.fail(
                "key_invalid",
                "`publicKey` is not an RSA or P-256 public key PEM.",
            )
        })?);
    }
    if let Some(text) = field(call, "jwks") {
        keys.extend(
            jwks(text, kid)
                .ok_or_else(|| call.fail("key_invalid", "`jwks` is not a JSON Web Key Set."))?,
        );
    }
    keys.retain(|k| k.is_rsa() == (alg == "RS256"));
    Ok(keys)
}

/// The RSA and P-256 keys of a JWKS (or one JWK), only the one named `kid` when it has ids.
fn jwks(text: &str, kid: Option<&str>) -> Option<Vec<PublicKey>> {
    let set: Value = serde_json::from_str(text).ok()?;
    let list = match set.get("keys") {
        Some(Value::Array(keys)) => keys.clone(),
        Some(_) => return None,
        None => vec![set],
    };
    let part = |jwk: &Value, name: &str| {
        jwk.get(name)
            .and_then(Value::as_str)
            .and_then(b64url_decode)
    };
    let mut keys = Vec::new();
    for jwk in &list {
        let id = jwk.get("kid").and_then(Value::as_str);
        if kid.is_some() && id.is_some() && id != kid {
            continue;
        }
        match jwk.get("kty").and_then(Value::as_str) {
            Some("RSA") => keys.push(PublicKey::RsaParts {
                n: part(jwk, "n")?,
                e: part(jwk, "e")?,
            }),
            Some("EC") if jwk.get("crv").and_then(Value::as_str) == Some("P-256") => {
                let mut point = vec![4_u8];
                point.extend(part(jwk, "x")?);
                point.extend(part(jwk, "y")?);
                keys.push(PublicKey::Ec(point));
            }
            _ => {}
        }
    }
    Some(keys)
}

const RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// A public key PEM: SPKI (`PUBLIC KEY`, RSA or P-256) or PKCS#1 (`RSA PUBLIC KEY`).
fn spki(text: &str) -> Option<PublicKey> {
    let (label, der) = pem(text)?;
    if label == "RSA PUBLIC KEY" {
        return Some(PublicKey::Rsa(der));
    }
    if label != "PUBLIC KEY" {
        return None;
    }
    let (0x30, outer, _) = tlv(&der)? else {
        return None;
    };
    let (0x30, algorithm, rest) = tlv(outer)? else {
        return None;
    };
    let (0x03, bits, _) = tlv(rest)? else {
        return None;
    };
    let key = bits.get(1..)?.to_vec();
    let has = |oid: &[u8]| algorithm.windows(oid.len()).any(|w| w == oid);
    if has(RSA_OID) {
        Some(PublicKey::Rsa(key))
    } else if has(EC_OID) && has(P256_OID) {
        Some(PublicKey::Ec(key))
    } else {
        None
    }
}

/// One DER element: its tag, content and what follows.
fn tlv(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return None;
        }
        let (len_bytes, rest) = rest.split_at_checked(count)?;
        let len = len_bytes
            .iter()
            .fold(0_usize, |n, b| (n << 8) | usize::from(*b));
        (len, rest)
    };
    let (content, after) = rest.split_at_checked(len)?;
    Some((tag, content, after))
}
