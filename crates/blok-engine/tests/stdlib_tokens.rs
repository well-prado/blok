//! Round trips through the token and signature nodes, the way two steps of a workflow chain
//! them: what one signs or encrypts, its partner verifies or decrypts (with keys made at test
//! time, so no private key sits in the repository).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use blok_engine::{CallOptions, Engine, EngineBuilder, MemorySecretStore};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};

fn engine(key: &[(&str, &str)]) -> Engine {
    let mut secrets = MemorySecretStore::new();
    let fields: BTreeMap<String, String> = key
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    secrets.insert("key".to_owned(), fields);
    EngineBuilder::new()
        .secrets(Arc::new(secrets))
        .build()
        .unwrap()
        .0
}

async fn outcome(engine: &Engine, node: &str, input: Value) -> Result<Value, String> {
    let options = CallOptions {
        connect: [("key".to_owned(), "key".to_owned())].into_iter().collect(),
        ..CallOptions::default()
    };
    engine
        .call_with_options(node, input, options)
        .await
        .map_err(|e| e.code)
}

async fn call(engine: &Engine, node: &str, input: Value) -> Value {
    match outcome(engine, node, input).await {
        Ok(out) => out,
        Err(code) => panic!("{node}: {code}"),
    }
}

/// The error code a call fails with.
async fn fails(engine: &Engine, node: &str, input: Value) -> String {
    match outcome(engine, node, input).await {
        Ok(out) => panic!("{node} answered {out}"),
        Err(code) => code,
    }
}

fn b64url_json(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

/// An HS256 token made here, independently of `jwt/sign@1`.
fn hs256(secret: &str, claims: &Value) -> String {
    let input = format!(
        "{}.{}",
        b64url_json(&json!({ "alg": "HS256", "typ": "JWT" })),
        b64url_json(claims)
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(tag.as_ref()))
}

/// Random bytes as lowercase hex: an AES key made at test time.
fn random_hex(n: usize) -> String {
    let mut bytes = vec![0_u8; n];
    SystemRandom::new().fill(&mut bytes).unwrap();
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn pem(label: &str, der: &[u8]) -> String {
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        STANDARD.encode(der)
    )
}

#[tokio::test]
async fn es256_tokens_verify_by_jwks() {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let point = pair.public_key().as_ref();
    let jwk = json!({ "kty": "EC", "crv": "P-256", "kid": "e1",
        "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) });
    let private = pem("PRIVATE KEY", pkcs8.as_ref());
    let issuer = engine(&[("privateKey", &private), ("kid", "e1")]);
    let input = json!({ "subject": "u1", "audience": "app", "expiresIn": 60 });
    let signed = call(&issuer, "jwt/sign@1", input).await;
    assert_eq!(signed["algorithm"], "ES256");
    let jwks = json!({ "keys": [jwk] }).to_string();
    let verifier = engine(&[("jwks", &jwks)]);
    let input = json!({ "token": signed["token"], "audience": "app" });
    let out = call(&verifier, "jwt/verify@1", input).await;
    assert_eq!(out["valid"], true, "{out}");
    assert_eq!(out["subject"], "u1");
}

/// RS256 with a key `openssl` makes, when the machine has it (ring makes no RSA keys).
#[tokio::test]
async fn rs256_tokens_verify_by_public_key() {
    let dir = std::env::temp_dir().join(format!("blok-rs256-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("key.pem");
    let made = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-out",
        ])
        .arg(&key)
        .output();
    if !made.is_ok_and(|o| o.status.success()) {
        eprintln!("openssl is not installed: RS256 signing not exercised");
        return;
    }
    let public = std::process::Command::new("openssl")
        .args(["pkey", "-pubout", "-in"])
        .arg(&key)
        .output()
        .unwrap();
    let modulus = std::process::Command::new("openssl")
        .args(["rsa", "-modulus", "-noout", "-in"])
        .arg(&key)
        .output()
        .unwrap();
    let private = std::fs::read_to_string(&key).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let issuer = engine(&[("privateKey", &private), ("kid", "r1")]);
    let signed = call(&issuer, "jwt/sign@1", json!({ "expiresIn": 60 })).await;
    assert_eq!(signed["algorithm"], "RS256");
    let public = String::from_utf8(public.stdout).unwrap();
    let verifier = engine(&[("publicKey", &public)]);
    let token = json!({ "token": signed["token"] });
    let out = call(&verifier, "jwt/verify@1", token.clone()).await;
    assert_eq!(out["valid"], true, "{out}");
    let jwks = json!({ "keys": [{ "kty": "RSA", "kid": "r1", "e": "AQAB",
        "n": URL_SAFE_NO_PAD.encode(hex_bytes(&String::from_utf8(modulus.stdout).unwrap())) }] });
    let by_set = engine(&[("jwks", &jwks.to_string())]);
    let out = call(&by_set, "jwt/verify@1", token).await;
    assert_eq!(out["valid"], true, "{out}");

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let ec = engine(&[("privateKey", &pem("PRIVATE KEY", pkcs8.as_ref()))]);
    let es256 = call(&ec, "jwt/sign@1", json!({ "expiresIn": 60 })).await;
    let out = call(
        &verifier,
        "jwt/verify@1",
        json!({ "token": es256["token"] }),
    )
    .await;
    assert_eq!(
        out["reason"], "invalid_signature",
        "an ES256 token to an RSA key"
    );
}

/// The bytes of `openssl rsa -modulus` output (`Modulus=<hex>`).
fn hex_bytes(text: &str) -> Vec<u8> {
    let hex = text.trim().trim_start_matches("Modulus=");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[tokio::test]
async fn encrypted_text_decrypts_after_a_rotation() {
    let old = random_hex(32);
    let new = random_hex(32);
    let before = engine(&[("secret", &old), ("kid", "k1")]);
    let sealed = call(
        &before,
        "crypto/encrypt@1",
        json!({ "plaintext": "olá", "aad": "u1" }),
    )
    .await;
    let after = engine(&[
        ("secret", &new),
        ("kid", "k2"),
        ("previous", &format!("k1:{old}")),
    ]);
    let input = json!({ "ciphertext": sealed["ciphertext"], "aad": "u1" });
    let out = call(&after, "crypto/decrypt@1", input).await;
    assert_eq!(
        out,
        json!({ "plaintext": "olá", "kid": "k1", "current": false })
    );
    let resealed = call(&after, "crypto/encrypt@1", json!({ "plaintext": "olá" })).await;
    assert_eq!(resealed["kid"], "k2");
    assert_ne!(sealed["ciphertext"], resealed["ciphertext"]);
}

#[tokio::test]
async fn signed_links_and_webhooks_verify_now() {
    let keys = engine(&[("secret", "k1")]);
    let link = call(
        &keys,
        "url/sign@1",
        json!({ "url": "https://a.example/d/1?x=%C3%A9#top", "expiresIn": 60 }),
    )
    .await;
    let out = call(&keys, "url/verify@1", json!({ "url": link["url"] })).await;
    assert_eq!(out["valid"], true, "{link} {out}");

    let hook = call(&keys, "webhook/sign@1", json!({ "payload": "{\"a\":1}" })).await;
    assert!(hook["id"].as_str().unwrap().starts_with("msg_"));
    let input = json!({ "payload": "{\"a\":1}", "headers": hook["headers"] });
    let out = call(&keys, "webhook/verify@1", input).await;
    assert_eq!(out["valid"], true, "{out}");
}

#[tokio::test]
async fn a_login_code_checks_with_hmac_verify() {
    let keys = engine(&[("secret", "k1")]);
    let made = call(&keys, "otp/code@1", json!({ "context": "ana@example.com" })).await;
    let code = made["code"].as_str().unwrap();
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|b| b.is_ascii_digit()));
    let input = json!({ "value": format!("ana@example.com:{code}"), "signature": made["hash"] });
    let out = call(&keys, "crypto/hmac-verify@1", input).await;
    assert_eq!(out["valid"], true);
}

#[tokio::test]
async fn a_totp_setup_gives_a_uri_for_its_secret() {
    let keys = engine(&[]);
    let input = json!({ "account": "ana@example.com", "issuer": "Acme Co" });
    let made = call(&keys, "otp/totp-setup@1", input).await;
    let secret = made["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 32);
    assert_eq!(
        made["uri"],
        format!(
            "otpauth://totp/Acme%20Co:ana%40example.com?secret={secret}&issuer=Acme%20Co&algorithm=SHA1&digits=6&period=30"
        )
    );
    let input = json!({ "secret": secret, "code": "000000", "window": 0 });
    let out = call(&keys, "otp/totp-verify@1", input).await;
    assert_eq!(out["step"], Value::Null);
}

#[tokio::test]
async fn encrypted_text_decrypts_only_unchanged_and_with_its_aad() {
    let keys = engine(&[("secret", &random_hex(32))]);
    let input = json!({ "plaintext": "123.456.789-09", "aad": "user_1" });
    let sealed = call(&keys, "crypto/encrypt@1", input).await;
    let ciphertext = sealed["ciphertext"].as_str().unwrap();
    assert!(ciphertext.starts_with("k1."), "{ciphertext}");
    let input = json!({ "ciphertext": ciphertext, "aad": "user_1" });
    let out = call(&keys, "crypto/decrypt@1", input).await;
    assert_eq!(
        out,
        json!({ "plaintext": "123.456.789-09", "kid": "k1", "current": true })
    );
    let input = json!({ "ciphertext": ciphertext, "aad": "user_2" });
    assert_eq!(
        fails(&keys, "crypto/decrypt@1", input).await,
        "decrypt_failed"
    );
    let mut changed = ciphertext.to_owned();
    let last = changed.pop().unwrap();
    changed.push(if last == 'A' { 'B' } else { 'A' });
    let input = json!({ "ciphertext": changed, "aad": "user_1" });
    assert_eq!(
        fails(&keys, "crypto/decrypt@1", input).await,
        "decrypt_failed"
    );
}

fn claims() -> Value {
    json!({ "sub": "user_1", "iss": "blok", "aud": ["app"], "iat": 1_700_000_000,
        "exp": 1_700_003_600, "role": "admin" })
}

#[tokio::test]
async fn hs256_signing_matches_an_independent_hmac() {
    let keys = engine(&[("secret", "k1")]);
    let input = json!({ "claims": { "role": "admin" }, "subject": "user_1", "issuer": "blok",
        "audience": ["app"], "expiresIn": 3600, "now": 1_700_000_000 });
    let signed = call(&keys, "jwt/sign@1", input).await;
    assert_eq!(signed["token"], hs256("k1", &claims()));
    let input = json!({ "token": signed["token"], "issuer": "blok", "audience": "app",
        "now": 1_700_000_010 });
    let out = call(&keys, "jwt/verify@1", input).await;
    let want = json!({ "valid": true, "reason": null, "subject": "user_1",
        "expiresAt": 1_700_003_600, "claims": claims() });
    assert_eq!(out, want);
}

/// `jwt/verify@1` with `key` `{secret: "k1"}` on a token signed by `secret`, at `now`.
async fn verify_hs256(secret: &str, claims: &Value, extra: Value) -> Value {
    let keys = engine(&[("secret", "k1"), ("previous", "k0")]);
    let mut input = json!({ "token": hs256(secret, claims), "now": 1_700_000_000 });
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    call(&keys, "jwt/verify@1", input).await
}

#[tokio::test]
async fn hs256_tokens_are_checked_for_time_issuer_audience_and_secret() {
    let reason = |out: Value| out["reason"].clone();
    let base = claims();
    let ok = verify_hs256("k1", &base, json!({})).await;
    assert_eq!(ok["valid"], true, "{ok}");
    let previous = verify_hs256("k0", &base, json!({})).await;
    assert_eq!(previous["valid"], true, "{previous}");
    let wrong = verify_hs256("k2", &base, json!({})).await;
    assert_eq!(reason(wrong), "invalid_signature");
    let expired = verify_hs256("k1", &base, json!({ "now": 1_700_003_660 })).await;
    assert_eq!(
        expired,
        json!({ "valid": false, "reason": "expired", "claims": null,
        "subject": null, "expiresAt": null })
    );
    let leeway = verify_hs256("k1", &base, json!({ "now": 1_700_003_659 })).await;
    assert_eq!(leeway["valid"], true);
    let issuer = verify_hs256("k1", &base, json!({ "issuer": "other" })).await;
    assert_eq!(reason(issuer), "wrong_issuer");
    let audience = verify_hs256("k1", &base, json!({ "audience": "admin" })).await;
    assert_eq!(reason(audience), "wrong_audience");
    let early = json!({ "sub": "x", "nbf": 1_700_001_000, "exp": 1_700_003_600 });
    let early = verify_hs256("k1", &early, json!({ "leeway": 0 })).await;
    assert_eq!(reason(early), "not_yet_valid");
    let no_exp = json!({ "sub": "1234567890", "name": "Ana", "iat": 1_516_239_022 });
    let missing = verify_hs256("k1", &no_exp, json!({})).await;
    assert_eq!(reason(missing), "missing_exp");
    let optional = verify_hs256("k1", &no_exp, json!({ "requireExp": false })).await;
    assert_eq!(optional["subject"], "1234567890", "{optional}");
}

#[tokio::test]
async fn unsigned_and_mismatched_algorithms_are_refused() {
    let none = format!(
        "{}.{}.",
        b64url_json(&json!({ "alg": "none" })),
        b64url_json(&claims())
    );
    let keys = engine(&[("secret", "k1")]);
    let out = call(
        &keys,
        "jwt/verify@1",
        json!({ "token": none, "now": 1_700_000_000 }),
    )
    .await;
    assert_eq!(out["reason"], "unsupported_algorithm");
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let issuer = engine(&[("privateKey", &pem("PRIVATE KEY", pkcs8.as_ref()))]);
    let signed = call(&issuer, "jwt/sign@1", json!({ "expiresIn": 60 })).await;
    let out = call(&keys, "jwt/verify@1", json!({ "token": signed["token"] })).await;
    assert_eq!(out["reason"], "unsupported_algorithm");
}

/// The SPKI header of an uncompressed P-256 public key.
const P256_SPKI: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

#[tokio::test]
async fn es256_tokens_verify_by_a_pem_public_key() {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let mut spki = P256_SPKI.to_vec();
    spki.extend_from_slice(pair.public_key().as_ref());
    let issuer = engine(&[("privateKey", &pem("PRIVATE KEY", pkcs8.as_ref()))]);
    let input = json!({ "subject": "u1", "expiresIn": 60 });
    let signed = call(&issuer, "jwt/sign@1", input).await;
    let verifier = engine(&[("publicKey", &pem("PUBLIC KEY", &spki))]);
    let input = json!({ "token": signed["token"] });
    let out = call(&verifier, "jwt/verify@1", input).await;
    assert_eq!(out["valid"], true, "{out}");
    assert_eq!(out["subject"], "u1");
}

/// RFC 4648 base32 (no padding), to give `otp/totp-verify@1` the RFC 6238 seeds.
fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The RFC 6238 appendix B table: time, then the SHA1, SHA256 and SHA512 codes.
const RFC_6238: [(i64, [&str; 3]); 6] = [
    (59, ["94287082", "46119246", "90693936"]),
    (1_111_111_109, ["07081804", "68084774", "25091201"]),
    (1_111_111_111, ["14050471", "67062674", "99943326"]),
    (1_234_567_890, ["89005924", "91819424", "93441116"]),
    (2_000_000_000, ["69279037", "90698825", "38618901"]),
    (20_000_000_000, ["65353130", "77737706", "47863826"]),
];

#[tokio::test]
async fn totp_matches_rfc_6238() {
    let seed = |len: usize| -> String {
        let ascii: Vec<u8> = b"1234567890".iter().copied().cycle().take(len).collect();
        base32(&ascii)
    };
    let algorithms = [
        ("SHA1", seed(20)),
        ("SHA256", seed(32)),
        ("SHA512", seed(64)),
    ];
    let keys = engine(&[]);
    for (now, codes) in RFC_6238 {
        for ((algorithm, secret), code) in algorithms.iter().zip(codes) {
            let input = json!({ "secret": secret, "code": code, "digits": 8,
                "algorithm": algorithm, "window": 0, "now": now });
            let out = call(&keys, "otp/totp-verify@1", input).await;
            let step = now / 30;
            assert_eq!(
                out,
                json!({ "valid": true, "step": step, "reason": null }),
                "{algorithm} at {now}"
            );
        }
    }
}

/// A Standard Webhooks signature computed here, independently of `webhook/sign@1`.
fn standard_signature(key: &[u8], id: &str, timestamp: i64, payload: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&key, format!("{id}.{timestamp}.{payload}").as_bytes());
    format!("v1,{}", STANDARD.encode(tag.as_ref()))
}

#[tokio::test]
async fn standard_webhooks_match_an_independent_hmac() {
    let key: Vec<u8> = (1..=24).collect();
    let secret = format!("whsec_{}", STANDARD.encode(&key));
    let payload = "{\"test\": 2432232314}";
    let signature = standard_signature(&key, "msg_1", 1_614_265_330, payload);
    let keys = engine(&[("secret", &secret)]);
    let input = json!({ "payload": payload, "id": "msg_1", "timestamp": 1_614_265_330 });
    let signed = call(&keys, "webhook/sign@1", input).await;
    assert_eq!(signed["signature"], signature);
    assert_eq!(signed["headers"]["webhook-signature"], signature);
    let input = json!({ "payload": payload, "headers": signed["headers"], "now": 1_614_265_335 });
    let out = call(&keys, "webhook/verify@1", input).await;
    let want = json!({ "valid": true, "reason": null, "id": "msg_1", "timestamp": 1_614_265_330 });
    assert_eq!(out, want);
    let svix = json!({ "Svix-Id": "msg_1", "Svix-Timestamp": "1614265330",
        "Svix-Signature": format!("v1,AAAA {signature}") });
    let input = json!({ "payload": payload, "headers": svix, "now": 1_614_265_330 });
    assert_eq!(call(&keys, "webhook/verify@1", input).await["valid"], true);
    let input = json!({ "payload": payload, "id": "msg_1", "timestamp": 1_614_265_330,
        "signature": signature, "now": 1_614_265_330 });
    assert_eq!(call(&keys, "webhook/verify@1", input).await["valid"], true);
    let input = json!({ "payload": "{\"test\": 1}", "id": "msg_1", "timestamp": 1_614_265_330,
        "signature": signature, "now": 1_614_265_330 });
    let out = call(&keys, "webhook/verify@1", input).await;
    assert_eq!(out["reason"], "invalid_signature");
    let rotated = engine(&[("secret", "whsec_AAAA"), ("previous", &secret)]);
    let input = json!({ "payload": payload, "headers": signed["headers"], "now": 1_614_265_330 });
    assert_eq!(
        call(&rotated, "webhook/verify@1", input).await["valid"],
        true
    );
}

/// BLOK-152: each endpoint gets its own secret, as Standard Webhooks wants: one the app stored
/// (`secret`), or one derived from the connection's key for an endpoint id (`derive`), answered as
/// the `whsec_` secret to give that receiver.
#[tokio::test]
async fn webhooks_sign_with_a_secret_per_endpoint() {
    let master = "whsec_AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcY";
    let keys = engine(&[("secret", master)]);
    let payload = "{\"a\":1}";
    let at = 1_614_265_330;

    let own: Vec<u8> = (30..=53).collect();
    let own_secret = format!("whsec_{}", STANDARD.encode(&own));
    let input = json!({ "payload": payload, "id": "msg_1", "timestamp": at, "secret": own_secret });
    let signed = call(&keys, "webhook/sign@1", input.clone()).await;
    assert_eq!(
        signed["signature"],
        standard_signature(&own, "msg_1", at, payload)
    );
    assert!(signed.get("secret").is_none(), "{signed}");
    // No `key` connection at all: the endpoint's own secret is enough.
    let unbound = EngineBuilder::new().build().unwrap().0;
    let out = unbound
        .call_with_options("webhook/sign@1", input, CallOptions::default())
        .await
        .unwrap();
    assert_eq!(out["signature"], signed["signature"]);

    let derive = |endpoint: &str| {
        let master: Vec<u8> = (1..=24).collect();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &master);
        hmac::sign(&key, format!("webhook-endpoint:{endpoint}").as_bytes())
            .as_ref()
            .to_vec()
    };
    let input = json!({ "payload": payload, "id": "msg_1", "timestamp": at, "derive": "ep_1" });
    let signed = call(&keys, "webhook/sign@1", input).await;
    let ep1 = derive("ep_1");
    assert_eq!(
        signed["signature"],
        standard_signature(&ep1, "msg_1", at, payload)
    );
    assert_eq!(signed["secret"], format!("whsec_{}", STANDARD.encode(&ep1)));
    let other = json!({ "payload": payload, "id": "msg_1", "timestamp": at, "derive": "ep_2" });
    let other = call(&keys, "webhook/sign@1", other).await;
    assert_ne!(other["signature"], signed["signature"]);
    // The receiver verifies with the secret it was given, and only that one.
    let receiver = engine(&[("secret", signed["secret"].as_str().unwrap())]);
    let input = json!({ "payload": payload, "headers": signed["headers"], "now": at });
    assert_eq!(
        call(&receiver, "webhook/verify@1", input.clone()).await["valid"],
        true
    );
    assert_eq!(call(&keys, "webhook/verify@1", input).await["valid"], false);

    let both = json!({ "payload": payload, "secret": "s", "derive": "ep_1" });
    assert_eq!(fails(&keys, "webhook/sign@1", both).await, "invalid_input");
    let no_key = engine(&[]);
    let input = json!({ "payload": payload, "derive": "ep_1" });
    assert_eq!(fails(&no_key, "webhook/sign@1", input).await, "key_missing");
}

#[tokio::test]
async fn a_psp_hmac_verifies_with_its_prefix() {
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"k1");
    let tag = hmac::sign(&key, b"1700000000.{\"id\":\"evt_1\"}");
    let hex = hex(tag.as_ref());
    let keys = engine(&[("secret", "k1")]);
    let input = json!({ "payload": "{\"id\":\"evt_1\"}", "scheme": "hmac",
        "timestamp": "1700000000", "signature": format!("v1={hex}"), "prefix": "v1=",
        "now": 1_700_000_000 });
    let out = call(&keys, "webhook/verify@1", input.clone()).await;
    assert_eq!(out["valid"], true, "{out}");
    let mut other = input;
    other["payload"] = json!("{\"id\":\"evt_2\"}");
    let out = call(&keys, "webhook/verify@1", other).await;
    assert_eq!(out["reason"], "invalid_signature");
}
