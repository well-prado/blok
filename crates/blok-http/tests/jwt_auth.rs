//! ADR 0030: JWT verification fit for a payment gateway.
//!
//! Tokens are signed here with `ring` directly, apart from the crate's own signer, so a bug in
//! one is not hidden by the same bug in the other.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_engine::FixedClock;
use blok_http::jwt::{
    JWKS_COOLDOWN_MS, JWKS_TTL_MS, JwksCache, JwksFetcher, JwtAuthenticator, JwtPolicy, hs256_kid,
};
use blok_http::{Authenticator, HeaderValue, HttpRequest, sign_jwt_hs256};
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair,
    RsaPublicKeyComponents,
};
use serde_json::{Value, json};

const NOW: u64 = 1_700_000_000;
const RSA_PKCS8: &[u8] = include_bytes!("fixtures/jwt-rsa-2048.pk8");

fn clock() -> Arc<FixedClock> {
    Arc::new(FixedClock::new(NOW * 1_000))
}

fn compact(header: &Value, claims: &Value, sign: impl FnOnce(&[u8]) -> Vec<u8>) -> String {
    let input = format!(
        "{}.{}",
        B64URL.encode(header.to_string()),
        B64URL.encode(claims.to_string())
    );
    let sig = sign(input.as_bytes());
    format!("{input}.{}", B64URL.encode(sig))
}

fn hs256(secret: &[u8], header: &Value, claims: &Value) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    compact(header, claims, |m| {
        ring::hmac::sign(&key, m).as_ref().to_vec()
    })
}

fn claims(extra: &Value) -> Value {
    let mut c = json!({ "sub": "usr_1", "exp": NOW + 600 });
    if let (Some(c), Some(extra)) = (c.as_object_mut(), extra.as_object()) {
        c.extend(extra.clone());
    }
    c
}

struct Rsa(RsaKeyPair);

impl Rsa {
    fn load() -> Self {
        Self(RsaKeyPair::from_pkcs8(RSA_PKCS8).unwrap())
    }

    fn sign(&self, kid: &str, claims: &Value) -> String {
        let header = json!({ "alg": "RS256", "kid": kid });
        compact(&header, claims, |m| {
            let mut sig = vec![0; self.0.public().modulus_len()];
            self.0
                .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), m, &mut sig)
                .unwrap();
            sig
        })
    }

    fn jwk(&self, kid: &str) -> Value {
        let c: RsaPublicKeyComponents<Vec<u8>> = self.0.public().into();
        json!({ "kty": "RSA", "kid": kid, "use": "sig", "alg": "RS256",
                "n": B64URL.encode(&c.n), "e": B64URL.encode(&c.e) })
    }
}

struct Ec(EcdsaKeyPair);

impl Ec {
    fn generate() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        Self(
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                .unwrap(),
        )
    }

    fn sign(&self, kid: &str, claims: &Value) -> String {
        let header = json!({ "alg": "ES256", "kid": kid });
        compact(&header, claims, |m| {
            let sig = self.0.sign(&SystemRandom::new(), m).unwrap();
            sig.as_ref().to_vec()
        })
    }

    fn jwk(&self, kid: &str) -> Value {
        let point = self.0.public_key().as_ref();
        json!({ "kty": "EC", "crv": "P-256", "kid": kid,
                "x": B64URL.encode(&point[1..33]), "y": B64URL.encode(&point[33..65]) })
    }
}

/// A JWKS endpoint that counts its requests; each one takes `delay`, like a real round trip.
struct Provider {
    doc: Mutex<Value>,
    fetches: AtomicUsize,
    down: AtomicBool,
    failures: Mutex<Vec<String>>,
    delay: Duration,
}

impl Provider {
    fn new(keys: Vec<Value>, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            doc: Mutex::new(json!({ "keys": keys })),
            fetches: AtomicUsize::new(0),
            down: AtomicBool::new(false),
            failures: Mutex::new(Vec::new()),
            delay,
        })
    }

    fn publish(&self, keys: Vec<Value>) {
        *self.doc.lock().unwrap() = json!({ "keys": keys });
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl JwksFetcher for Provider {
    async fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        if self.down.load(Ordering::SeqCst) {
            return Err("503 Service Unavailable".to_owned());
        }
        Ok(self.doc.lock().unwrap().to_string().into_bytes())
    }

    fn failed(&self, _url: &str, reason: &str) {
        self.failures.lock().unwrap().push(reason.to_owned());
    }
}

fn with_jwks(provider: &Arc<Provider>, clock: &Arc<FixedClock>) -> JwtAuthenticator {
    let cache = JwksCache::new(
        "https://id.example/.well-known/jwks.json",
        Arc::clone(provider) as Arc<dyn JwksFetcher>,
        Arc::clone(clock) as _,
    );
    JwtAuthenticator::new(vec![b'h'; 32])
        .with_jwks(Arc::new(cache))
        .with_clock(Arc::clone(clock) as _)
}

#[test]
fn every_token_must_carry_exp_and_expires_with_a_small_leeway() {
    let secret = &[b'k'; 32];
    let header = json!({ "alg": "HS256" });
    let policy = JwtPolicy {
        leeway_secs: 30,
        ..JwtPolicy::default()
    };
    let auth = JwtAuthenticator::new(secret.to_vec())
        .with_clock(clock())
        .with_policy(policy);
    let at = |exp: Value| hs256(secret, &header, &json!({ "sub": "usr_1", "exp": exp }));

    let no_exp = hs256(secret, &header, &json!({ "sub": "usr_1" }));
    assert!(auth.verify_token(&no_exp).is_none(), "a token without exp");
    assert!(auth.verify_token(&at(json!(NOW + 60))).is_some());
    assert!(
        auth.verify_token(&at(json!(NOW - 10))).is_some(),
        "in the leeway"
    );
    assert!(auth.verify_token(&at(json!(NOW - 30))).is_none(), "expired");
    assert!(
        auth.verify_token(&at(json!(NOW - 3_600))).is_none(),
        "expired"
    );
    assert!(auth.verify_token(&at(json!("4102444800"))).is_none());
    assert!(auth.verify_token(&at(json!(null))).is_none());

    let strict = JwtAuthenticator::new(secret.to_vec()).with_clock(clock());
    assert!(strict.verify_token(&at(json!(NOW - 1))).is_none());

    // The crate's own signer never issues a token without exp.
    let signed = sign_jwt_hs256(secret, &json!({ "sub": "usr_1" }));
    let payload: Value =
        serde_json::from_slice(&B64URL.decode(signed.split('.').nth(1).unwrap()).unwrap()).unwrap();
    assert!(payload["exp"].as_u64().is_some(), "{payload}");
}

#[test]
fn issuer_audience_and_max_age_are_enforced() {
    let secret = &[b'k'; 32];
    let header = json!({ "alg": "HS256" });
    let policy = JwtPolicy {
        leeway_secs: 0,
        issuer: Some("https://id.example".to_owned()),
        audience: Some("payments".to_owned()),
        max_age_secs: Some(3_600),
    };
    let auth = JwtAuthenticator::new(secret.to_vec())
        .with_clock(clock())
        .with_policy(policy);
    let ok = |extra: Value| auth.verify_token(&hs256(secret, &header, &claims(&extra)));
    let good = json!({ "iss": "https://id.example", "aud": "payments", "iat": NOW - 60 });

    assert!(ok(good.clone()).is_some());
    let mut listed = good.clone();
    listed["aud"] = json!(["dashboard", "payments"]);
    assert!(ok(listed).is_some(), "aud as an array");
    for (claim, bad) in [
        ("iss", json!("https://evil.example")),
        ("iss", json!(null)),
        ("aud", json!("dashboard")),
        ("aud", json!(["dashboard"])),
        ("iat", json!(NOW - 3_601)),
        ("iat", json!(NOW + 120)),
        ("iat", json!(null)),
    ] {
        let mut claims = good.clone();
        claims[claim] = bad.clone();
        if bad.is_null() {
            claims.as_object_mut().unwrap().remove(claim);
        }
        assert!(ok(claims).is_none(), "{claim} = {bad}");
    }
}

#[tokio::test]
async fn a_rotated_secret_keeps_old_tokens_valid_until_it_is_dropped() {
    let (old, new) = (
        b"old-secret-old-secret-old-secret".as_slice(),
        b"new-secret-new-secret-new-secret".as_slice(),
    );
    let auth = JwtAuthenticator::new(new.to_vec())
        .with_previous_secrets([old.to_vec()])
        .with_clock(clock());
    let kid_of = |s: &[u8]| json!({ "alg": "HS256", "kid": hs256_kid(s) });
    let body = claims(&json!({}));

    let by_old = hs256(old, &kid_of(old), &body);
    assert!(
        auth.verify_token(&by_old).is_some(),
        "issued before rotation"
    );
    let before_kids = hs256(old, &json!({ "alg": "HS256" }), &body);
    assert!(
        auth.verify_token(&before_kids).is_some(),
        "issued before ADR 0030"
    );
    assert!(
        auth.verify_token(&hs256(new, &kid_of(new), &body))
            .is_some()
    );

    let forged = b"forged-forged-forged-forged-forg";
    assert!(
        auth.verify_token(&hs256(forged, &kid_of(old), &body))
            .is_none()
    );
    assert!(
        auth.verify_token(&hs256(forged, &json!({ "alg": "HS256" }), &body))
            .is_none()
    );
    assert_ne!(hs256_kid(old), hs256_kid(new));
    // Pinned in crates/blok-registry/tests/auth_session_handlers.rs: `@blok/auth` derives the same.
    assert_eq!(
        hs256_kid(b"ssssssssssssssssssssssssssssssss"),
        "1c5407e603976059"
    );

    // The same through the HTTP port, from a bearer header.
    let req = HttpRequest {
        headers: BTreeMap::from([(
            "Authorization".to_owned(),
            HeaderValue::Single(format!("Bearer {by_old}")),
        )]),
        ..HttpRequest::default()
    };
    assert_eq!(auth.authenticate(&req).await.unwrap().subject, "usr_1");

    let dropped = JwtAuthenticator::new(new.to_vec()).with_clock(clock());
    assert!(
        dropped.verify_token(&by_old).is_none(),
        "old secret retired"
    );
    assert!(dropped.authenticate(&req).await.is_none());
}

/// A bearer token decides alone: when it fails, the browser's cookie does not sign the request
/// in, or the cross-site write guard (which leaves a request with a bearer token alone) would
/// be bypassed by any junk `Authorization: Bearer` next to the cookie.
#[tokio::test]
async fn a_failed_bearer_token_never_falls_back_to_the_cookie() {
    let secret = b"cookie-secret-cookie-secret-cook".as_slice();
    let auth = JwtAuthenticator::new(secret.to_vec()).with_clock(clock());
    let good = hs256(secret, &json!({ "alg": "HS256" }), &claims(&json!({})));
    let request = |pairs: &[(&str, String)]| HttpRequest {
        headers: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), HeaderValue::Single(v.clone())))
            .collect(),
        ..HttpRequest::default()
    };
    let cookie = ("cookie", format!("blok_session={good}"));
    assert!(
        auth.authenticate(&request(std::slice::from_ref(&cookie)))
            .await
            .is_some()
    );
    let junk = ("authorization", "Bearer junk".to_owned());
    assert!(
        auth.authenticate(&request(&[junk, cookie.clone()]))
            .await
            .is_none()
    );
    let bearer = ("authorization", format!("Bearer {good}"));
    assert!(auth.authenticate(&request(&[bearer])).await.is_some());
    // `Basic` is not a token this authenticator reads: the cookie still signs in, and the
    // cross-site guard treats the request as signed in by cookie.
    let basic = ("authorization", "Basic dXNlcjpwYXNz".to_owned());
    assert!(
        auth.authenticate(&request(&[basic, cookie]))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn jwks_keys_verify_rs256_and_es256_and_follow_rotation() {
    let (rsa, ec1, ec2) = (Rsa::load(), Ec::generate(), Ec::generate());
    let provider = Provider::new(vec![rsa.jwk("rsa-1"), ec1.jwk("ec-1")], Duration::ZERO);
    let clock = clock();
    let auth = with_jwks(&provider, &clock);
    let body = claims(&json!({}));

    let rs = rsa.sign("rsa-1", &body);
    assert_eq!(auth.verify(&rs).await.unwrap().subject, "usr_1");
    assert!(auth.verify(&ec1.sign("ec-1", &body)).await.is_some());
    assert_eq!(provider.fetches(), 1, "keys are cached");
    assert!(
        auth.verify_token(&rs).is_none(),
        "the sync path is HS256 only"
    );
    let expired = claims(&json!({ "exp": NOW - 1 }));
    assert!(auth.verify(&rsa.sign("rsa-1", &expired)).await.is_none());

    // The provider rotates: ec-2 replaces ec-1. Tokens naming ec-2 fetch the new set.
    provider.publish(vec![rsa.jwk("rsa-1"), ec2.jwk("ec-2")]);
    clock.advance_ms(JWKS_COOLDOWN_MS);
    assert!(auth.verify(&ec2.sign("ec-2", &body)).await.is_some());
    assert_eq!(provider.fetches(), 2);
    assert!(
        auth.verify(&ec1.sign("ec-1", &body)).await.is_none(),
        "withdrawn"
    );
    assert!(
        auth.verify(&rs).await.is_some(),
        "unchanged key still verifies"
    );

    // A key withdrawn without a new kid stops verifying once the set is older than the TTL.
    provider.publish(vec![ec2.jwk("ec-2")]);
    clock.advance_ms(JWKS_TTL_MS);
    let fresh_rs = rsa.sign("rsa-1", &claims(&json!({ "exp": NOW + JWKS_TTL_MS })));
    assert!(auth.verify(&fresh_rs).await.is_none(), "revoked at the TTL");
    assert_eq!(provider.fetches(), 3);
}

#[tokio::test]
async fn alg_confusion_and_unsigned_tokens_are_refused() {
    let rsa = Rsa::load();
    let provider = Provider::new(vec![rsa.jwk("rsa-1")], Duration::ZERO);
    let clock = clock();
    let auth = with_jwks(&provider, &clock);
    let body = claims(&json!({}));
    assert!(auth.verify(&rsa.sign("rsa-1", &body)).await.is_some());

    // HS256 "signed" with the public key, in every form an attacker can download.
    let c: RsaPublicKeyComponents<Vec<u8>> = rsa.0.public().into();
    let jwk = rsa.jwk("rsa-1").to_string();
    for public in [rsa.0.public().as_ref(), c.n.as_slice(), jwk.as_bytes()] {
        for header in [
            json!({ "alg": "HS256", "kid": "rsa-1" }),
            json!({ "alg": "HS256" }),
        ] {
            assert!(auth.verify(&hs256(public, &header, &body)).await.is_none());
        }
    }

    let unsigned = |alg: &str| compact(&json!({ "alg": alg }), &body, |_| Vec::new());
    for alg in ["none", "None", "NONE", ""] {
        assert!(auth.verify(&unsigned(alg)).await.is_none(), "alg {alg}");
    }
    let raw = format!("{}.", unsigned("none").trim_end_matches('.'));
    assert!(auth.verify(&raw).await.is_none());

    // An algorithm the key was not issued for, and headers this verifier does not accept.
    let es_by_rsa = compact(&json!({ "alg": "ES256", "kid": "rsa-1" }), &body, |m| {
        let mut sig = vec![0; rsa.0.public().modulus_len()];
        rsa.0
            .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), m, &mut sig)
            .unwrap();
        sig
    });
    assert!(auth.verify(&es_by_rsa).await.is_none());
    let secret = &[b'h'; 32];
    for header in [
        json!({ "alg": "HS512" }),
        json!({ "alg": "PS256" }),
        json!({ "alg": "HS256", "crit": ["exp"] }),
        json!({ "alg": "HS256", "kid": 7 }),
    ] {
        assert!(
            auth.verify(&hs256(secret, &header, &body)).await.is_none(),
            "{header}"
        );
    }
    assert!(
        auth.verify(&hs256(secret, &json!({ "alg": "HS256" }), &body))
            .await
            .is_some()
    );

    // RS256 with no JWKS configured.
    let hs_only = JwtAuthenticator::new(secret.to_vec()).with_clock(clock);
    assert!(hs_only.verify(&rsa.sign("rsa-1", &body)).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_storm_of_unknown_kids_fetches_the_jwks_once_per_cooldown() {
    let ec = Ec::generate();
    let provider = Provider::new(vec![ec.jwk("ec-1")], Duration::from_millis(50));
    let clock = clock();
    let auth = Arc::new(with_jwks(&provider, &clock));
    let body = claims(&json!({ "exp": NOW + 3_600 }));
    let storm = |round: usize| {
        let tokens: Vec<String> = (0..500)
            .map(|i| ec.sign(&format!("made-up-{round}-{i}"), &body))
            .collect();
        let auth = Arc::clone(&auth);
        async move {
            let tasks: Vec<_> = tokens
                .into_iter()
                .map(|t| {
                    let auth = Arc::clone(&auth);
                    tokio::spawn(async move { auth.verify(&t).await.is_some() })
                })
                .collect();
            for task in tasks {
                assert!(!task.await.unwrap(), "an unknown kid verified");
            }
        }
    };

    storm(1).await;
    assert_eq!(provider.fetches(), 1, "500 unknown kids, one fetch");
    storm(2).await;
    assert_eq!(
        provider.fetches(),
        1,
        "within the cooldown: no fetch, no wait"
    );
    assert!(auth.verify(&ec.sign("ec-1", &body)).await.is_some());

    clock.advance_ms(JWKS_COOLDOWN_MS);
    storm(3).await;
    assert_eq!(provider.fetches(), 2);

    // The provider goes down: one attempt per cooldown, and the keys held keep working.
    provider.down.store(true, Ordering::SeqCst);
    clock.advance_ms(JWKS_COOLDOWN_MS);
    storm(4).await;
    assert_eq!(provider.fetches(), 3);
    assert_eq!(provider.failures.lock().unwrap().len(), 1);
    assert!(auth.verify(&ec.sign("ec-1", &body)).await.is_some());
}

/// `cargo test --release -p blok-http --test jwt_auth -- --ignored --nocapture`
#[tokio::test]
#[ignore = "measurement: run in release"]
async fn measure_verification_cost_per_request() {
    const ROUNDS: u32 = 20_000;
    let (rsa, ec) = (Rsa::load(), Ec::generate());
    let provider = Provider::new(vec![rsa.jwk("rsa-1"), ec.jwk("ec-1")], Duration::ZERO);
    let clock = Arc::new(FixedClock::new(NOW * 1_000));
    let auth = with_jwks(&provider, &clock).with_previous_secrets([b"old".to_vec()]);
    let body = json!({ "sub": "usr_1", "roles": ["admin"], "exp": 4_102_444_800_u64 });
    let hs = sign_jwt_hs256(&[b'h'; 32], &body);

    let start = Instant::now();
    for _ in 0..ROUNDS * 10 {
        std::hint::black_box(auth.verify_token(std::hint::black_box(&hs)));
    }
    let per = start.elapsed().as_nanos() / u128::from(ROUNDS * 10);
    println!("HS256 verify_token: {per} ns/token");
    for (name, token) in [
        ("HS256", hs.clone()),
        ("RS256", rsa.sign("rsa-1", &body)),
        ("ES256", ec.sign("ec-1", &body)),
    ] {
        assert!(auth.verify(&token).await.is_some(), "{name}");
        let start = Instant::now();
        for _ in 0..ROUNDS {
            std::hint::black_box(auth.verify(std::hint::black_box(&token)).await);
        }
        let per = start.elapsed().as_nanos() / u128::from(ROUNDS);
        println!("{name} verify: {per} ns/token");
    }
}
