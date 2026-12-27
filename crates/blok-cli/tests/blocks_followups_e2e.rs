//! Blocks v2 follow-ups on a real app: `@blok/ledger` 1.1 (hold sweep, balanced property inputs,
//! `doctor --reuse` clean), `@blok/audit` 1.1 and `@blok/auth` 3.1, each ejected by `blokctl add
//! block` and run by `blokctl test --properties` in its own worker.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::Value;

fn fresh_root(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("blok-blocks-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    root
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"),
    )
    .await
}

async fn app_with(label: &str, block: &[&str]) -> PathBuf {
    let root = fresh_root(label);
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("app");
    let mut args = vec!["add", "block"];
    args.extend_from_slice(block);
    cli(&dir, &args).await.unwrap();
    dir
}

async fn sql(dir: &Path, statement: &str) -> Vec<Value> {
    use blok_engine::{SqlGateway, SqlStatement};
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    );
    let store = blok_store_sql::SqlStore::connect(&dsn).await.unwrap();
    let statement = SqlStatement {
        sql: statement.to_owned(),
        params: vec![],
        expect: None,
    };
    store
        .run(&[statement])
        .await
        .unwrap()
        .into_iter()
        .flat_map(|r| r.rows)
        .map(Value::Object)
        .collect()
}

#[tokio::test]
async fn ledger_sweeps_expired_holds_and_checks_postings_on_balanced_inputs() {
    let dir = app_with("ledger", &["@blok/ledger", "--db", "sql"]).await;
    cli(&dir, &["check"]).await.unwrap();
    let reuse = cli(&dir, &["doctor", "--reuse"]).await.unwrap();
    assert!(!reuse.contains("builtin_queue"), "{reuse}");
    cli(&dir, &["migrate", "up"]).await.unwrap();
    for (id, expires, status) in [
        ("h_old", "'2020-01-01T00:00:00.000Z'", "open"),
        ("h_live", "'2999-01-01T00:00:00.000Z'", "open"),
        ("h_forever", "NULL", "open"),
        ("h_done", "'2020-01-01T00:00:00.000Z'", "captured"),
    ] {
        sql(&dir, &format!(
            "INSERT INTO blok_ledger_holds (id, idempotency_key, request_hash, account, currency, amount, status, expires_at, created_at) VALUES ('{id}', 'k_{id}', 'x', 'acct', 'BRL', 100, '{status}', {expires}, '2019-01-01T00:00:00.000Z')"
        ))
        .await;
    }
    let out = cli(&dir, &["run", "workflows/ledger/expire-holds@1"])
        .await
        .unwrap();
    assert!(out.contains("h_old") && !out.contains("h_live"), "{out}");
    let rows = sql(&dir, "SELECT id, status FROM blok_ledger_holds ORDER BY id").await;
    let status: Vec<(String, String)> = rows
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        status,
        [
            ("h_done", "captured"),
            ("h_forever", "open"),
            ("h_live", "open"),
            ("h_old", "released")
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );

    let props = cli(&dir, &["test", "--properties", "ledger/post"])
        .await
        .unwrap();
    let held: u32 = props
        .split("held on ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap();
    // Without `balance` the generated lines almost never add up to zero (19 postings in 200).
    assert!(held >= 50, "{props}");
}

type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, axum::http::HeaderMap, String)>>>;

/// A store that takes every request and keeps it: method, path, headers and body.
async fn fake_store() -> (String, Seen, tokio::task::JoinHandle<()>) {
    let seen: Seen = std::sync::Arc::default();
    let keep = std::sync::Arc::clone(&seen);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method,
              uri: axum::http::Uri,
              headers: axum::http::HeaderMap,
              body: String| {
            let keep = std::sync::Arc::clone(&keep);
            async move {
                keep.lock().unwrap().push((
                    method.to_string(),
                    uri.path().to_owned(),
                    headers,
                    body,
                ));
                axum::http::StatusCode::OK
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, seen, task)
}

const SEALED: &str = "INSERT INTO blok_audit_seals (stream, seq, hash, sealed_at) VALUES ('orders', 3, 'cdce7d71e9f6630c860b9941b7c0817b68da8b4a553794ee7a75213679b422ef', '2026-12-01T00:05:00.000Z')";

#[tokio::test]
async fn audit_ships_seals_to_an_http_store_and_an_s3_bucket() {
    let dir = app_with("audit", &["@blok/audit", "--db", "sql", "--with", "ship"]).await;
    cli(&dir, &["check"]).await.unwrap();
    cli(&dir, &["doctor", "--reuse"]).await.unwrap();
    let tests = cli(&dir, &["test", "--properties", "audit/"])
        .await
        .unwrap();
    assert!(tests.contains(" 0 failed"), "{tests}");
    cli(&dir, &["migrate", "up"]).await.unwrap();
    sql(&dir, SEALED).await;

    let (url, seen, task) = fake_store().await;
    let field = format!("url={url}/seals");
    let add = [
        "connection",
        "add",
        "seal-store",
        "--name",
        "seal-store",
        "--field",
    ];
    let mut args = add.to_vec();
    args.extend([field.as_str(), "--field", "token=t0ken"]);
    cli(&dir, &args).await.unwrap();
    let out = cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    assert!(out.contains("\"orders\""), "{out}");
    {
        let got = seen.lock().unwrap();
        let (method, path, headers, body) = &got[0];
        assert_eq!((method.as_str(), path.as_str()), ("POST", "/seals"));
        assert_eq!(headers["idempotency-key"], "blok-audit:orders:3");
        assert_eq!(headers["authorization"], "Bearer t0ken");
        let seal: Value = serde_json::from_str(body).unwrap();
        assert_eq!(seal["seq"], 3);
        assert_eq!(seal["hash"].as_str().unwrap().len(), 64);
    }
    let rows = sql(&dir, "SELECT sent_at, send_error FROM blok_audit_seals").await;
    assert!(
        rows[0]["sent_at"].is_string() && rows[0]["send_error"].is_null(),
        "{rows:?}"
    );
    // A sent seal is not sent again.
    cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);

    // An S3 bucket: a PUT of audit-seals/<stream>/<seq>.json signed with Signature V4, locked.
    sql(&dir, "UPDATE blok_audit_seals SET sent_at = NULL").await;
    let bucket = format!("url={url}/audit-bucket");
    let mut args = add.to_vec();
    args.extend([
        bucket.as_str(),
        "--field",
        "region=us-east-1",
        "--field",
        "accessKeyId=AKIDEXAMPLE",
        "--field",
        "secretAccessKey=secret",
        "--field",
        "retainDays=3650",
    ]);
    cli(&dir, &args).await.unwrap();
    cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    let got = seen.lock().unwrap();
    let (method, path, headers, _) = &got[1];
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("PUT", "/audit-bucket/audit-seals/orders/3.json")
    );
    let auth = headers["authorization"].to_str().unwrap();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/")
            && auth.contains("/us-east-1/s3/aws4_request")
            && auth.contains("x-amz-object-lock-mode"),
        "{auth}"
    );
    assert_eq!(headers["x-amz-object-lock-mode"], "COMPLIANCE");
    assert!(
        headers["x-amz-object-lock-retain-until-date"]
            .to_str()
            .unwrap()
            .starts_with("2036-")
    );
    drop(got);
    task.abort();
}

/// On Postgres the app's role loses UPDATE, DELETE and TRUNCATE on the audit events: appending
/// still works, rewriting fails (BLOK-163). Runs when `BLOK_TEST_POSTGRES_URL` names a server.
#[tokio::test]
async fn on_postgres_the_app_role_cannot_rewrite_audit_events() {
    use blok_engine::{SqlGateway, SqlStatement};
    let Ok(admin_dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let (role, schema) = (format!("blok_app_{nanos}"), format!("blok_audit_{nanos}"));
    let admin = blok_store_sql::SqlStore::connect(&admin_dsn).await.unwrap();
    let run = |sql: String| SqlStatement {
        sql,
        params: vec![],
        expect: None,
    };
    admin
        .run(&[run(format!("CREATE ROLE {role} LOGIN PASSWORD 'pw'"))])
        .await
        .unwrap();
    admin
        .run(&[run(format!("CREATE SCHEMA {schema} AUTHORIZATION {role}"))])
        .await
        .unwrap();
    let base = admin_dsn.rsplit_once('@').unwrap().1;
    let host_db = base.split('?').next().unwrap();
    let app_dsn = format!("postgres://{role}:pw@{host_db}?options=-c%20search_path%3D{schema}");

    let dir = app_with("audit-pg", &["@blok/audit", "--db", "sql"]).await;
    let up = cli(&dir, &["migrate", "up", "--db", &app_dsn])
        .await
        .unwrap();
    assert!(up.contains("append_only.postgres.sql"), "{up}");
    let app = blok_store_sql::SqlStore::connect(&app_dsn).await.unwrap();
    app.run(&[run(
        "INSERT INTO blok_audit_events (id, stream, seq, actor, action, at, prev_hash, hash) VALUES ('e1', 's', 1, 'a', 'x', 't', 'p', 'h')".to_owned(),
    )])
    .await
    .unwrap();
    for rewrite in [
        "UPDATE blok_audit_events SET actor = 'mallory'",
        "DELETE FROM blok_audit_events",
        "TRUNCATE blok_audit_events",
    ] {
        let err = app.run(&[run(rewrite.to_owned())]).await.unwrap_err();
        assert!(
            err.message.contains("permission denied"),
            "{rewrite}: {}",
            err.message
        );
    }
    app.close().await;
    admin
        .run(&[run(format!("DROP SCHEMA {schema} CASCADE"))])
        .await
        .unwrap();
    admin
        .run(&[run(format!("DROP ROLE {role}"))])
        .await
        .unwrap();
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    user: &str,
    body: Value,
) -> (u16, Value) {
    use tower::ServiceExt as _;
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer dev:{user}"))
        .header("content-type", "application/json")
        // No socket under `oneshot`: the caller's address, as a proxy would pass it.
        .header("x-forwarded-for", "198.51.100.7")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `@blok/auth` 3.1 over HTTP: the signed-in user lists only their own API keys (never a hash),
/// and turning TOTP off needs a code.
#[tokio::test]
async fn auth_lists_api_keys_and_turns_totp_off_over_http() {
    let dir = app_with(
        "auth",
        &["@blok/auth", "--db", "sql", "--with", "api-keys,totp"],
    )
    .await;
    cli(&dir, &["check"]).await.unwrap();
    // The dev server keeps its database in memory: the rows come as a migration of the app.
    std::fs::write(
        dir.join("migrations/0099_seed.sql"),
        "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_ana', 'ana@example.com', '!', 'sql', 'x');
         INSERT INTO blok_auth_api_keys (id, user_id, name, prefix, key_hash, scopes, created_at) VALUES ('key_a', 'usr_ana', 'CI', 'bk_a', 'hash_a', '[]', 5);
         INSERT INTO blok_auth_api_keys (id, user_id, name, prefix, key_hash, scopes, created_at) VALUES ('key_b', 'usr_bob', 'CI', 'bk_b', 'hash_b', '[]', 5);
         INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) VALUES ('usr_ana', 'JBSWY3DPEHPK3PXP', 1, 1);",
    )
    .unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    let app = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe)
        .await
        .unwrap()
        .into_router();
    let (status, keys) = call(&app, "GET", "/auth/api-keys", "usr_ana", Value::Null).await;
    assert_eq!(status, 200, "{keys}");
    let keys = keys["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert_eq!(keys[0]["keyId"], "key_a");
    assert!(!keys[0].to_string().contains("hash_"), "{keys:?}");

    let (status, enrolled) = call(&app, "POST", "/auth/totp/enroll", "usr_ana", Value::Null).await;
    assert_eq!(status, 409, "TOTP is on already: {enrolled}");
    let wrong = serde_json::json!({ "code": "000000" });
    let (status, _) = call(&app, "POST", "/auth/totp/disable", "usr_ana", wrong).await;
    assert_eq!(status, 400);
    let (status, _) = call(
        &app,
        "POST",
        "/auth/totp/recovery-codes",
        "usr_bob",
        serde_json::json!({ "code": "000000" }),
    )
    .await;
    assert_eq!(status, 409, "usr_bob has no TOTP");
}

/// `add block --with <feature>` on a block already ejected adds only that feature's files, keeps
/// the app's edits and the features it had, and needs no `--force` (BLOK-161).
#[tokio::test]
async fn a_feature_is_added_to_an_ejected_block_without_force() {
    let dir = app_with("features", &["@blok/auth", "--db", "sql", "--with", "code"]).await;
    let login = dir.join("workflows/v1/auth/login/login.json");
    let edited = std::fs::read_to_string(&login)
        .unwrap()
        .replace(r#""allowSignup": false"#, r#""allowSignup": true"#);
    std::fs::write(&login, &edited).unwrap();

    let out = cli(&dir, &["add", "block", "@blok/auth", "--with", "totp"])
        .await
        .unwrap();
    assert!(out.contains("Added --with totp to @blok/auth"), "{out}");
    assert!(
        dir.join("nodes/v1/auth/totp-disable/totp-disable.mjs")
            .is_file()
    );
    assert!(
        dir.join("nodes/v1/auth/request-code/request-code.mjs")
            .is_file()
    );
    assert!(!dir.join("nodes/v1/auth/api-key-create").exists());
    assert_eq!(std::fs::read_to_string(&login).unwrap(), edited);
    cli(&dir, &["check"]).await.unwrap();

    let again = cli(&dir, &["add", "block", "@blok/auth", "--with", "totp,code"])
        .await
        .unwrap();
    assert!(again.contains("nothing to add"), "{again}");
    let other = cli(
        &dir,
        &[
            "add",
            "block",
            "@blok/auth",
            "--db",
            "drizzle",
            "--with",
            "api-keys",
        ],
    )
    .await
    .unwrap_err();
    assert!(other.message.contains("--db sql"), "{}", other.message);
    // An upgrade keeps both features.
    let upgraded = cli(&dir, &["upgrade", "block", "@blok/auth"])
        .await
        .unwrap();
    assert!(upgraded.contains("0 conflict(s)"), "{upgraded}");
    assert!(
        dir.join("nodes/v1/auth/totp-disable/totp-disable.mjs")
            .is_file()
    );
}

/// What the fake `OpenID` provider learned from the sign-in it serves.
#[derive(Default)]
struct Provider {
    nonce: String,
    challenge: String,
    tokens: usize,
}

type Shared = std::sync::Arc<std::sync::Mutex<Provider>>;

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// An ES256 `id_token` for `claims`, signed by `key`, and the provider's JWKS.
fn sign_es256(key: &ring::signature::EcdsaKeyPair, claims: &Value) -> String {
    let head = b64(br#"{"alg":"ES256","typ":"JWT","kid":"k1"}"#);
    let body = b64(claims.to_string().as_bytes());
    let input = format!("{head}.{body}");
    let rng = ring::rand::SystemRandom::new();
    let sig = key.sign(&rng, input.as_bytes()).unwrap();
    format!("{input}.{}", b64(sig.as_ref()))
}

fn es256_key() -> ring::signature::EcdsaKeyPair {
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap()
}

/// A provider with discovery, a JWKS and a token endpoint that checks the PKCE verifier and
/// answers an `id_token` carrying the nonce the authorization URL sent.
async fn fake_provider() -> (String, Shared, tokio::task::JoinHandle<()>) {
    use axum::routing::{get, post};
    use ring::signature::KeyPair as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let key = std::sync::Arc::new(es256_key());
    let point = key.public_key().as_ref().to_vec();
    let jwks = serde_json::json!({ "keys": [{
        "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": "k1",
        "x": b64(&point[1..33]), "y": b64(&point[33..65]),
    }]});
    let meta = serde_json::json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
    });
    let shared: Shared = std::sync::Arc::default();
    let (seen, iss) = (std::sync::Arc::clone(&shared), issuer.clone());
    let token = move |body: String| {
        let form: std::collections::HashMap<String, String> = body
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let (seen, key, iss) = (
            std::sync::Arc::clone(&seen),
            std::sync::Arc::clone(&key),
            iss.clone(),
        );
        async move {
            let mut p = seen.lock().unwrap();
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
            if form.get("code").map(String::as_str) != Some("code-1")
                || b64(digest.as_ref()) != p.challenge
            {
                let refused = serde_json::json!({ "error": "invalid_grant" });
                return (axum::http::StatusCode::BAD_REQUEST, axum::Json(refused));
            }
            p.tokens += 1;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let claims = serde_json::json!({
                "iss": iss, "aud": "client-1", "sub": "google-42", "email": "Ana@Example.com",
                "email_verified": true, "nonce": p.nonce, "iat": now, "exp": now + 600,
            });
            let answer = serde_json::json!({ "id_token": sign_es256(&key, &claims), "token_type": "Bearer" });
            (axum::http::StatusCode::OK, axum::Json(answer))
        }
    };
    let app = axum::Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move { axum::Json(meta) }),
        )
        .route("/jwks", get(move || async move { axum::Json(jwks) }))
        .route("/token", post(token));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (issuer, shared, task)
}

async fn get_route(app: &axum::Router, uri: &str) -> (u16, Option<String>, Value) {
    get_route_as(app, uri, "").await
}

/// The provider's answer, in the browser that started the sign-in.
async fn oidc_callback(app: &axum::Router, state: &str) -> (u16, Option<String>, Value) {
    let uri = format!("/auth/oidc/callback?code=code-1&state={state}");
    get_route_as(app, &uri, &format!("blok_oidc_state={state}")).await
}

async fn get_route_as(app: &axum::Router, uri: &str, cookie: &str) -> (u16, Option<String>, Value) {
    use tower::ServiceExt as _;
    let request = axum::http::Request::builder()
        .uri(uri)
        .header("cookie", cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    let status = res.status().as_u16();
    let location = res
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, location, body)
}

fn query_param(url: &str, name: &str) -> String {
    let query = url.split_once('?').unwrap().1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .unwrap()
        .to_owned()
}

/// `@blok/auth` OIDC (BLOK-161): start sends the browser to the provider with PKCE; the callback
/// trades the code, checks the `id_token` with `jwt/verify@1` against the provider's JWKS, signs a
/// new user up from the verified e-mail and opens a session; the same callback again is refused,
/// and a token for another sign-in (another nonce) is refused too.
#[tokio::test]
async fn auth_signs_in_with_an_openid_provider() {
    let (issuer, provider, _task) = fake_provider().await;
    let dir = app_with("oidc", &["@blok/auth", "--db", "sql", "--with", "oidc"]).await;
    let redirect = "https://app.example/auth/oidc/callback";
    let fields = [
        format!("issuer={issuer}"),
        "clientId=client-1".to_owned(),
        format!("redirectUri={redirect}"),
    ];
    let mut args = vec!["connection", "add", "oidc", "--name", "oidc"];
    for field in &fields {
        args.extend(["--field", field.as_str()]);
    }
    cli(&dir, &args).await.unwrap();
    cli(&dir, &["check"]).await.unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    let app = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe)
        .await
        .unwrap()
        .into_router();

    let (status, location, _) = get_route(&app, "/auth/oidc/start?returnTo=/app").await;
    let url = location.unwrap_or_else(|| panic!("no redirect ({status})"));
    assert!(url.starts_with(&format!("{issuer}/authorize?")), "{url}");
    assert_eq!(query_param(&url, "code_challenge_method"), "S256");
    assert_eq!(query_param(&url, "client_id"), "client-1");
    let state = query_param(&url, "state");
    {
        let mut p = provider.lock().unwrap();
        p.challenge = query_param(&url, "code_challenge");
        p.nonce = "another-sign-in".to_owned();
    }
    let (status, _, refused) = oidc_callback(&app, &state).await;
    assert_eq!(status, 401, "a token minted with another nonce: {refused}");

    let (_, location, _) = get_route(&app, "/auth/oidc/start?returnTo=/app").await;
    let url = location.unwrap();
    let state = query_param(&url, "state");
    {
        let mut p = provider.lock().unwrap();
        p.challenge = query_param(&url, "code_challenge");
        p.nonce = query_param(&url, "nonce");
    }
    // The link of somebody else's sign-in, opened in a browser that started none, or another one.
    let callback = format!("/auth/oidc/callback?code=code-1&state={state}");
    for cookie in ["", "blok_oidc_state=another"] {
        let (status, _, refused) = get_route_as(&app, &callback, cookie).await;
        assert_eq!(status, 400, "{cookie}: {refused}");
    }
    assert_eq!(provider.lock().unwrap().tokens, 1, "no trade for them");
    let (status, _, session) = oidc_callback(&app, &state).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["created"], true, "{session}");
    assert_eq!(session["returnTo"], "/app");
    let user = session["userId"].as_str().unwrap();
    assert_eq!(session["token"], format!("dev:{user}"));
    assert_eq!(provider.lock().unwrap().tokens, 2);

    let (status, _, again) = oidc_callback(&app, &state).await;
    assert_eq!(status, 400, "the state is spent: {again}");
    assert_eq!(provider.lock().unwrap().tokens, 2, "no second trade");
}

/// BLOK-199/203: `blokctl test` leaves the project's mail outbox alone (dev still writes it), and
/// `blokctl run` hands a workflow its input as the request body.
#[tokio::test]
async fn mail_tests_write_nothing_and_run_takes_the_body() {
    let dir = app_with("mail", &["@blok/mail", "--db", "resend"]).await;
    let out = cli(&dir, &["test", "mail/send-template@1"]).await.unwrap();
    assert!(out.contains("passed"), "{out}");
    assert!(
        !dir.join(".blok/mail-outbox").exists(),
        "a test case wrote to the project"
    );
    let input = r#"{"to":"ana@example.com","template":"welcome","subject":"Oi"}"#;
    let out = cli(&dir, &["run", "workflows/mail/send@1", "--input", input])
        .await
        .unwrap();
    let sent: Value = serde_json::from_str(&out).unwrap();
    let id = sent["messageId"].as_str().expect(&out);
    assert!(dir.join(format!(".blok/mail-outbox/{id}.eml")).is_file());
}

type Mails = std::sync::Arc<std::sync::Mutex<Vec<(Option<String>, Value)>>>;

/// Resend as the block sees it: keeps each mail with its `Idempotency-Key`.
async fn fake_resend() -> (String, Mails) {
    let mails = Mails::default();
    let seen = std::sync::Arc::clone(&mails);
    let app = axum::Router::new().route(
        "/emails",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(mail): axum::Json<Value>| async move {
                let key = headers
                    .get("idempotency-key")
                    .map(|k| k.to_str().unwrap().to_owned());
                seen.lock().unwrap().push((key, mail));
                axum::Json(serde_json::json!({ "id": "re_1" }))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, mails)
}

/// CORE-31: the caller's own body, a text part, a reply address, and one key per step, so a run
/// that sends again after a crash mails nobody twice.
#[tokio::test]
async fn mail_sends_the_callers_body_once_per_step() {
    let (url, mails) = fake_resend().await;
    let dir = app_with("mail-resend", &["@blok/mail", "--db", "resend"]).await;
    let base = format!("baseUrl={url}/");
    let connection = ["connection", "add", "resend", "--name", "mail"];
    let fields = ["--field", "apiKey=re_test", "--field", base.as_str()];
    cli(&dir, &[&connection[..], &fields[..]].concat())
        .await
        .unwrap();
    cli(&dir, &["check"]).await.unwrap();

    let input = r#"{"to":"ana@example.com","template":"receipt","subject":"Oi","html":"<b>Pago</b>","text":"Pago","replyTo":"loja@example.com"}"#;
    let out = cli(
        &dir,
        &[
            "run",
            "workflows/mail/send@1",
            "--input",
            input,
            "--run-id",
            "run-7",
        ],
    )
    .await
    .unwrap();
    assert!(out.contains("re_1"), "{out}");
    let mails = mails.lock().unwrap().clone();
    let (key, mail) = &mails[0];
    assert_eq!(key.as_deref(), Some("run-7:mail"));
    assert_eq!(mail["html"], "<b>Pago</b>");
    assert_eq!(mail["text"], "Pago");
    assert_eq!(mail["reply_to"], "loja@example.com");
}

type Letters = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// An SMTP server on loopback: keeps every line it is sent, and says yes, except to the command
/// that starts as `no` does, which it answers with `no`'s reply (an empty one hangs up).
async fn fake_smtp(no: Option<(&'static str, &'static str)>) -> (u16, Letters) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let letters = Letters::default();
    let seen = std::sync::Arc::clone(&letters);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (read, mut write) = socket.into_split();
            write.write_all(b"220 fake\r\n").await.unwrap();
            let mut lines = BufReader::new(read).lines();
            let mut body = false;
            while let Ok(Some(line)) = lines.next_line().await {
                let reply: &[u8] = match line.as_str() {
                    "." => b"250 taken\r\n",
                    _ if body => b"",
                    "DATA" => b"354 go on\r\n",
                    l if l.starts_with("EHLO") => b"250-fake\r\n250 AUTH PLAIN\r\n",
                    l if l.starts_with("AUTH") => b"235 ok\r\n",
                    _ => b"250 ok\r\n",
                };
                let refusal = no.filter(|(command, _)| !body || *command == ".");
                let refusal = refusal.filter(|(command, _)| line.starts_with(command));
                let reply = refusal.map_or(reply, |(_, reply)| reply.as_bytes());
                let hangs_up = refusal.is_some_and(|(_, reply)| reply.is_empty());
                body = line == "DATA" || (body && line != ".");
                seen.lock().unwrap().push(line);
                if hangs_up || write.write_all(reply).await.is_err() {
                    break;
                }
            }
        }
    });
    (port, letters)
}

/// BLOK-220: the `smtp` adapter sends through the connection's server, under `serve` too, and says
/// so when the connection names none; the `resend` adapter does not eject the SMTP client.
#[tokio::test]
async fn mail_sends_over_smtp() {
    const CLIENT: &str = "nodes/v1/mail/send/smtp.mjs";
    let resend = app_with("mail-no-smtp", &["@blok/mail", "--db", "resend"]).await;
    assert!(!resend.join(CLIENT).exists());

    let (port, letters) = fake_smtp(None).await;
    let dir = app_with("mail-smtp", &["@blok/mail", "--db", "smtp"]).await;
    assert!(dir.join(CLIENT).is_file());
    let port = format!("port={port}");
    let connection = ["connection", "add", "smtp", "--name", "mail"];
    let fields = [
        "--field",
        "host=127.0.0.1",
        "--field",
        port.as_str(),
        "--field",
        "user=ana",
        "--field",
        "password=s3cret",
        "--field",
        "from=Loja <no-reply@loja.com>",
    ];
    cli(&dir, &[&connection[..], &fields[..]].concat())
        .await
        .unwrap();
    let checked = cli(&dir, &["check"]).await.unwrap();
    assert!(!checked.contains("smtp.mjs"), "{checked}");
    cli(
        &dir,
        &["test", "mail/send-template@1", "mail/send-template@2"],
    )
    .await
    .unwrap();

    let input =
        r#"{"to":"ana@example.com","template":"receipt","subject":"Pago","text":"Recebemos."}"#;
    let out = cli(&dir, &["run", "workflows/mail/send@1", "--input", input])
        .await
        .unwrap();
    assert!(out.contains("@loja.com>"), "{out}");
    let sent = letters.lock().unwrap().clone();
    let has = |line: &str| sent.iter().any(|l| l == line);
    assert!(has("MAIL FROM:<no-reply@loja.com>"), "{sent:?}");
    assert!(has("RCPT TO:<ana@example.com>"), "{sent:?}");
    assert!(has("Subject: Pago") && has("UmVjZWJlbW9zLg=="), "{sent:?}");
    assert!(!dir.join(".blok/mail-outbox").exists());

    let two = r#"{"to":"ana@example.com, bia@example.com","template":"receipt","subject":"Pago"}"#;
    let refused = cli(&dir, &["run", "workflows/mail/send@1", "--input", two]).await;
    assert!(format!("{refused:?}").contains("not one email address"));
}

/// BLOK-388: `mail/send-template@2` says why SMTP sent nothing, and whether trying again is safe.
#[tokio::test]
async fn mail_over_smtp_says_why_it_failed() {
    let dir = app_with("mail-smtp-errors", &["@blok/mail", "--db", "smtp"]).await;
    let input = r#"{"to":"ana@example.com","template":"receipt","subject":"Pago","text":"Oi"}"#;
    for (no, code) in [
        (("AUTH", "535 wrong password\r\n"), "unauthorized"),
        (("AUTH", "454 try later\r\n"), "upstream_unavailable"),
        (("RCPT", "450 greylisted\r\n"), "upstream_unavailable"),
        (("RCPT", "550 no such user\r\n"), "provider_rejected"),
        (("DATA", ""), "upstream_unavailable"),
        ((".", "554 spam\r\n"), "provider_rejected"),
        ((".", ""), "maybe_sent"),
    ] {
        let (port, _letters) = fake_smtp(Some(no)).await;
        let connection = serde_json::json!({ "host": "127.0.0.1",
            "port": port.to_string(), "user": "ana", "password": "s3cret", "from": "loja@loja.com" });
        let secrets = serde_json::json!({ "connections": { "mail": { "provider": "smtp", "fields": connection } } }).to_string();
        std::fs::write(dir.join(".blok/connections.secret.json"), secrets).unwrap();
        let run = async |node: &str| cli(&dir, &["run", node, "--input", input]).await;
        let failed = format!("{:?}", run("mail/send-template@2").await);
        assert!(failed.contains(code), "{no:?}: {failed}");
        assert!(!failed.contains("s3cret"), "{failed}");
        // The released node keeps the errors it always had.
        let before = format!("{:?}", run("mail/send-template@1").await);
        assert!(
            !before.contains(code) && before.contains("SMTP"),
            "{no:?}: {before}"
        );
    }
}

/// BLOK-388: what each refusal of Resend means to `mail/send-template@2`.
#[tokio::test]
async fn mail_over_resend_says_why_it_failed() {
    let dir = app_with("mail-resend-errors", &["@blok/mail", "--db", "resend"]).await;
    let input = r#"{"to":"ana@example.com","template":"receipt","subject":"Pago","text":"Oi"}"#;
    for (status, name, code) in [
        (401, "missing_api_key", "unauthorized"),
        (403, "validation_error", "provider_rejected"),
        (
            409,
            "concurrent_idempotent_requests",
            "upstream_unavailable",
        ),
        (429, "daily_quota_exceeded", "quota_exceeded"),
        (429, "rate_limit_exceeded", "rate_limited"),
        (500, "internal_server_error", "upstream_unavailable"),
    ] {
        let status = axum::http::StatusCode::from_u16(status).unwrap();
        let answer = axum::Json(serde_json::json!({ "name": name, "message": "no" }));
        let app = axum::Router::new().fallback(move || async move { (status, answer) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let secrets = serde_json::json!({ "connections": { "mail": { "provider": "resend",
            "fields": { "apiKey": "re_test", "baseUrl": url } } } });
        std::fs::write(
            dir.join(".blok/connections.secret.json"),
            secrets.to_string(),
        )
        .unwrap();
        let sent = cli(&dir, &["run", "mail/send-template@2", "--input", input]).await;
        let failed = format!("{sent:?}");
        assert!(failed.contains(code), "{name}: {failed}");
    }
}

/// Adds the `oidc` connection with `fields` and serves the app as `blokctl dev` does.
async fn oidc_dev_app(dir: &Path, fields: &[String]) -> axum::Router {
    let mut args = vec!["connection", "add", "oidc", "--name", "oidc"];
    for field in fields {
        args.extend(["--field", field.as_str()]);
    }
    cli(dir, &args).await.unwrap();
    cli(dir, &["check"]).await.unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    blok_cli::commands::dev::build_project_dev_server(dir, None, probe)
        .await
        .unwrap()
        .into_router()
}

/// Starts a sign-in at `start`, lets `provider` answer it, and follows the callback: the
/// provider's authorization URL and the callback's status and answer.
async fn oidc_sign_in(app: &axum::Router, provider: &Shared, start: &str) -> (String, u16, Value) {
    let (status, location, _) = get_route(app, start).await;
    let url = location.unwrap_or_else(|| panic!("no redirect ({status})"));
    {
        let mut p = provider.lock().unwrap();
        p.challenge = query_param(&url, "code_challenge");
        p.nonce = query_param(&url, "nonce");
    }
    let state = query_param(&url, "state");
    let (status, _, answer) = oidc_callback(app, &state).await;
    (url, status, answer)
}

fn oidc_fields(prefix: &str, issuer: &str) -> [String; 3] {
    [
        format!("{prefix}issuer={issuer}"),
        format!("{prefix}clientId=client-1"),
        format!("{prefix}redirectUri=https://app.example/auth/oidc/callback"),
    ]
}

/// BLOK-190: an `OpenID` Connect sign-in of a user with TOTP on opens no session at the callback;
/// it answers a pending token that `POST /auth/mfa/verify` trades, with a recovery code, for the
/// session: a wrong code keeps it, and it opens one session only.
#[tokio::test]
async fn auth_oidc_holds_a_totp_user_for_the_second_factor() {
    let (issuer, provider, _task) = fake_provider().await;
    let dir = app_with(
        "oidc-mfa",
        &["@blok/auth", "--db", "sql", "--with", "code,totp,oidc"],
    )
    .await;
    let recovery = ring::digest::digest(&ring::digest::SHA256, b"usr_ana:abcdefghij");
    let recovery = recovery.as_ref().iter().fold(String::new(), |mut hex, b| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
        hex
    });
    // The dev server keeps its database in memory: the rows come as a migration of the app.
    std::fs::write(
        dir.join("migrations/0099_seed.sql"),
        format!(
            "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_ana', 'ana@example.com', '!', 'sql', 'x');
             INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) VALUES ('usr_ana', 'JBSWY3DPEHPK3PXP', 1, 1);
             INSERT INTO blok_auth_recovery_codes (user_id, code_hash, created_at) VALUES ('usr_ana', '{recovery}', 1);"
        ),
    )
    .unwrap();
    let app = oidc_dev_app(&dir, &oidc_fields("", &issuer)).await;

    let (_, status, held) = oidc_sign_in(&app, &provider, "/auth/oidc/start?returnTo=/app").await;
    assert_eq!(status, 200, "{held}");
    assert_eq!(held["totpRequired"], true, "{held}");
    assert_eq!(held["returnTo"], "/app");
    assert!(
        held.get("token").is_none() && held.get("refreshToken").is_none(),
        "{held}"
    );
    let pending = held["pendingToken"].as_str().expect("a pending token");
    assert!(pending.starts_with("mfa_"), "{pending}");

    let verify = |code: &str| serde_json::json!({ "pendingToken": pending, "totpCode": code });
    let (status, wrong) = call(&app, "POST", "/auth/mfa/verify", "x", verify("000000")).await;
    assert_eq!(status, 401, "{wrong}");
    let (status, session) =
        call(&app, "POST", "/auth/mfa/verify", "x", verify("abcde-fghij")).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["userId"], "usr_ana");
    assert_eq!(session["token"], "dev:usr_ana");
    let (status, again) = call(&app, "POST", "/auth/mfa/verify", "x", verify("abcde-fghij")).await;
    assert_eq!(status, 401, "spent: {again}");
}

/// BLOK-191: two `OpenID` Connect providers in one app. `?provider=google` signs in with the
/// connection's `google.*` fields and the callback trades the code with that provider; the plain
/// fields stay the default provider, and an unknown provider is refused.
#[tokio::test]
async fn auth_oidc_signs_in_with_a_second_provider() {
    let (default_issuer, default_provider, _a) = fake_provider().await;
    let (google_issuer, google, _b) = fake_provider().await;
    let dir = app_with("oidc-two", &["@blok/auth", "--db", "sql", "--with", "oidc"]).await;
    let mut fields = oidc_fields("", &default_issuer).to_vec();
    fields.extend(oidc_fields("google.", &google_issuer));
    let app = oidc_dev_app(&dir, &fields).await;

    let (url, status, session) =
        oidc_sign_in(&app, &google, "/auth/oidc/start?provider=google").await;
    assert!(
        url.starts_with(&format!("{google_issuer}/authorize?")),
        "{url}"
    );
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["provider"], "google");
    assert_eq!(session["created"], true);
    assert_eq!(session["totpRequired"], false);
    assert_eq!(google.lock().unwrap().tokens, 1);
    assert_eq!(default_provider.lock().unwrap().tokens, 0);

    let (url, status, session) = oidc_sign_in(&app, &default_provider, "/auth/oidc/start").await;
    assert!(
        url.starts_with(&format!("{default_issuer}/authorize?")),
        "{url}"
    );
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["provider"], "oidc");
    assert_eq!(
        session["created"], false,
        "the same verified e-mail: {session}"
    );
    assert_eq!(default_provider.lock().unwrap().tokens, 1);

    let (status, location, refused) = get_route(&app, "/auth/oidc/start?provider=nope").await;
    assert_eq!((status, location), (400, None), "{refused}");
}

/// A passkey (`WebAuthn`) authenticator for the e2e: a P-256 key and the bytes a browser would send.
struct Authenticator {
    key: ring::signature::EcdsaKeyPair,
    credential_id: Vec<u8>,
}

const RP_ID: &str = "app.example";
const ORIGIN: &str = "https://app.example";

fn sha256(data: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .to_vec()
}

/// CBOR head of a byte string of `len` bytes (lengths under 65536).
fn cbor_bytes(len: usize) -> Vec<u8> {
    match len {
        0..=23 => vec![0x40 | u8::try_from(len).unwrap()],
        24..=255 => vec![0x58, u8::try_from(len).unwrap()],
        _ => {
            let mut head = vec![0x59];
            head.extend(u16::try_from(len).unwrap().to_be_bytes());
            head
        }
    }
}

impl Authenticator {
    fn new(credential_id: &[u8]) -> Self {
        use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self {
            key,
            credential_id: credential_id.to_vec(),
        }
    }

    /// Authenticator data: rpIdHash, flags, sign count and, with `attested`, the credential and
    /// its COSE key (ES256: kty EC2, alg -7, crv P-256, x, y).
    fn auth_data(&self, flags: u8, count: u32, attested: bool) -> Vec<u8> {
        use ring::signature::KeyPair as _;
        let mut data = sha256(RP_ID.as_bytes());
        data.push(flags);
        data.extend(count.to_be_bytes());
        if attested {
            let point = self.key.public_key().as_ref();
            data.extend([0u8; 16]);
            data.extend(
                u16::try_from(self.credential_id.len())
                    .unwrap()
                    .to_be_bytes(),
            );
            data.extend(&self.credential_id);
            data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
            data.extend(&point[1..33]);
            data.extend([0x22, 0x58, 0x20]);
            data.extend(&point[33..65]);
        }
        data
    }

    fn client_data(kind: &str, challenge: &Value) -> Vec<u8> {
        serde_json::json!({ "type": kind, "challenge": challenge, "origin": ORIGIN })
            .to_string()
            .into_bytes()
    }

    /// What `navigator.credentials.create()` answers for `options` (attestation none).
    fn create(&self, options: &Value) -> Value {
        let auth_data = self.auth_data(0x45, 0, true);
        let mut attestation = vec![0xa3, 0x63];
        attestation.extend(b"fmt");
        attestation.push(0x64);
        attestation.extend(b"none");
        attestation.push(0x67);
        attestation.extend(b"attStmt");
        attestation.extend([0xa0, 0x68]);
        attestation.extend(b"authData");
        attestation.extend(cbor_bytes(auth_data.len()));
        attestation.extend(&auth_data);
        let id = b64(&self.credential_id);
        serde_json::json!({
            "id": id, "rawId": id, "type": "public-key",
            "response": {
                "clientDataJSON": b64(&Self::client_data("webauthn.create", &options["challenge"])),
                "attestationObject": b64(&attestation),
                "transports": ["internal"]
            }
        })
    }

    /// What `navigator.credentials.get()` answers for `options`, with sign count `count`.
    fn get(&self, options: &Value, count: u32) -> Value {
        let auth_data = self.auth_data(0x05, count, false);
        let client_data = Self::client_data("webauthn.get", &options["challenge"]);
        let mut signed = auth_data.clone();
        signed.extend(sha256(&client_data));
        let rng = ring::rand::SystemRandom::new();
        let signature = self.key.sign(&rng, &signed).unwrap();
        let id = b64(&self.credential_id);
        serde_json::json!({
            "id": id, "rawId": id, "type": "public-key",
            "response": {
                "clientDataJSON": b64(&client_data),
                "authenticatorData": b64(&auth_data),
                "signature": b64(signature.as_ref()),
                "userHandle": null
            }
        })
    }
}

/// Registers `authenticator` for `user` over HTTP (both steps) and signs in with it.
async fn passkey_register_and_sign_in(
    app: &axum::Router,
    user: &str,
    authenticator: &Authenticator,
) -> (u16, Value) {
    let (status, options) = call(
        app,
        "POST",
        "/auth/passkeys/register/options",
        user,
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{options}");
    assert_eq!(options["rp"]["id"], RP_ID, "{options}");
    let body =
        serde_json::json!({ "credential": authenticator.create(&options), "name": "Laptop" });
    let (status, stored) = call(app, "POST", "/auth/passkeys/register", user, body).await;
    assert_eq!(status, 201, "{stored}");
    assert_eq!(stored["algorithm"], -7, "{stored}");
    let (status, options) = call(
        app,
        "POST",
        "/auth/passkeys/login/options",
        "x",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{options}");
    let body = serde_json::json!({ "credential": authenticator.get(&options, 1) });
    let (status, answer) = call(app, "POST", "/auth/passkeys/login", "x", body.clone()).await;
    let (again, _) = call(app, "POST", "/auth/passkeys/login", "x", body).await;
    assert_eq!(again, 401, "the challenge is spent");
    (status, answer)
}

/// BLOK-188: a passkey is registered by the signed-in user and signs them in with a session like
/// the other sign-ins; a user with TOTP on is held at a pending token for `POST /auth/mfa/verify`,
/// as after an `OpenID` Connect sign-in. The passkeys list and delete are the user's own.
#[tokio::test]
async fn auth_registers_a_passkey_and_signs_in_with_it() {
    let dir = app_with(
        "passkeys",
        &["@blok/auth", "--db", "sql", "--with", "totp,passkeys"],
    )
    .await;
    // The site's id and origin: an app sets BLOK_PUBLIC_WEBAUTHN_RP_ID and _ORIGINS; this test
    // writes them into its ejected workflows (a test cannot set the process environment).
    for flow in [
        "passkey-register-options",
        "passkey-register",
        "passkey-login-options",
        "passkey-login",
    ] {
        let path = dir.join(format!("workflows/v1/auth/{flow}/{flow}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("${env.BLOK_PUBLIC_WEBAUTHN_RP_ID}", RP_ID)
            .replace("${env.BLOK_PUBLIC_WEBAUTHN_ORIGINS}", ORIGIN)
            .replace("${env.BLOK_PUBLIC_WEBAUTHN_RP_NAME}", "Example");
        std::fs::write(&path, text).unwrap();
    }
    let recovery = sha256(b"usr_bob:abcdefghij")
        .iter()
        .fold(String::new(), |mut hex, b| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
            hex
        });
    // The dev server keeps its database in memory: the rows come as a migration of the app.
    std::fs::write(
        dir.join("migrations/0099_seed.sql"),
        format!(
            "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_ana', 'ana@example.com', '!', 'sql', 'x');
             INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_bob', 'bob@example.com', '!', 'sql', 'x');
             INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) VALUES ('usr_bob', 'JBSWY3DPEHPK3PXP', 1, 1);
             INSERT INTO blok_auth_recovery_codes (user_id, code_hash, created_at) VALUES ('usr_bob', '{recovery}', 1);"
        ),
    )
    .unwrap();
    cli(&dir, &["check"]).await.unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    let app = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe)
        .await
        .unwrap()
        .into_router();

    let ana = Authenticator::new(b"cred-ana");
    let (status, session) = passkey_register_and_sign_in(&app, "usr_ana", &ana).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["totpRequired"], false, "{session}");
    assert_eq!(session["userId"], "usr_ana");
    assert_eq!(session["token"], "dev:usr_ana");

    let bob = Authenticator::new(b"cred-bob");
    let (status, held) = passkey_register_and_sign_in(&app, "usr_bob", &bob).await;
    assert_eq!(status, 200, "{held}");
    assert_eq!(held["totpRequired"], true, "{held}");
    assert!(held.get("token").is_none(), "{held}");
    let pending = held["pendingToken"].as_str().expect("a pending token");
    let verify = serde_json::json!({ "pendingToken": pending, "totpCode": "abcde-fghij" });
    let (status, session) = call(&app, "POST", "/auth/mfa/verify", "x", verify).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["token"], "dev:usr_bob");

    let (status, list) = call(&app, "GET", "/auth/passkeys", "usr_ana", Value::Null).await;
    assert_eq!(status, 200, "{list}");
    let list = list["passkeys"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["credentialId"], b64(b"cred-ana"));
    assert!(!list[0].to_string().contains("public"), "{list:?}");
    let bobs = format!("/auth/passkeys/{}", b64(b"cred-bob"));
    let (status, _) = call(&app, "DELETE", &bobs, "usr_ana", Value::Null).await;
    assert_eq!(status, 404, "another user's passkey");
    let anas = format!("/auth/passkeys/{}", b64(b"cred-ana"));
    let (status, _) = call(&app, "DELETE", &anas, "usr_ana", Value::Null).await;
    assert_eq!(status, 200);
}

/// BLOK-210: a sign-in code or magic link of a user with TOTP on is spent and held, like an
/// `OpenID` Connect or passkey sign-in: the answer is `totpRequired` and a pending token that
/// `POST /auth/mfa/verify` trades for the session, so the user never starts over. A user without
/// TOTP gets the session at once, and a client that sends `totpCode` with the code still does.
/// `--with code,magic-link` alone (no oidc, no passkeys) ships `/auth/mfa/verify`.
#[tokio::test]
async fn auth_code_and_magic_link_hold_a_totp_user_for_the_second_factor() {
    let dir = app_with(
        "code-mfa",
        &[
            "@blok/auth",
            "--db",
            "sql",
            "--with",
            "code,magic-link,totp",
        ],
    )
    .await;
    assert!(
        dir.join("workflows/v1/auth/mfa-verify/mfa-verify.json")
            .is_file()
    );
    // The dev server keeps its database in memory: the rows come as a migration of the app.
    std::fs::write(
        dir.join("migrations/0099_seed.sql"),
        "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_ana', 'ana@example.com', '!', 'sql', 'x');
         INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) VALUES ('usr_ana', 'JBSWY3DPEHPK3PXP', 1, 1);
         INSERT INTO blok_auth_recovery_codes (user_id, code_hash, created_at) VALUES ('usr_ana', '6733b1d03695b936a6864b034057971f933e00a2d3973fe9455f3a6e6bc64b0f', 1), ('usr_ana', 'a011cae4150c8b70b20c7e8e46e53a6d4ea4ec5a38fe4203a53d046ff9dc08cf', 1), ('usr_ana', '9092f81a3177a8ddde96b72a65243b25cf6adef23c8bcf8104028fb4ac482659', 1);
         INSERT INTO blok_auth_codes (id, email, code_hash, attempts, max_attempts, expires_at, created_at) VALUES ('lc_ana', 'ana@example.com', 'dfc65ec6219f045528813efd7599c976e3ad7d60623ac11cc15a0241fcdeabab', 0, 5, 4102444800, 1);
         INSERT INTO blok_auth_codes (id, email, code_hash, attempts, max_attempts, expires_at, created_at) VALUES ('lc_ana2', 'ana@example.com', 'e04c7a5426d3833d7fcef487a32d8ae6df5ff61af1840da5f3a8613c6e0c3cd7', 0, 5, 4102444800, 0);
         INSERT INTO blok_auth_codes (id, email, code_hash, attempts, max_attempts, expires_at, created_at) VALUES ('lc_bob', 'bob@example.com', 'c75dd1aa62f13022a8b5637bffed28a93e53353cdbde76c1f3e716350db81899', 0, 5, 4102444800, 1);
         INSERT INTO blok_auth_magic_links (token_hash, email, expires_at, created_at) VALUES ('ab8e5f37e2d2f12e97bff7d4e52dadcada0a72114c046874a94a5b9a648fe695', 'ana@example.com', 4102444800, 1);",
    )
    .unwrap();
    cli(&dir, &["check"]).await.unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    let app = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe)
        .await
        .unwrap()
        .into_router();
    let finish = |held: &Value, code: &str| serde_json::json!({ "pendingToken": held["pendingToken"], "totpCode": code });
    let assert_held = |held: &Value| {
        assert_eq!(held["totpRequired"], true, "{held}");
        assert!(
            held.get("token").is_none_or(Value::is_null)
                && held.get("refreshToken").is_none_or(Value::is_null),
            "{held}"
        );
        assert!(
            held["pendingToken"]
                .as_str()
                .is_some_and(|t| t.starts_with("mfa_")),
            "{held}"
        );
    };

    // A sign-in code: spent, held, finished with a recovery code.
    let body = serde_json::json!({ "email": "ana@example.com", "code": "123456" });
    let (status, held) = call(&app, "POST", "/auth/code/verify", "x", body.clone()).await;
    assert_eq!(status, 200, "{held}");
    assert_held(&held);
    let (status, spent) = call(&app, "POST", "/auth/code/verify", "x", body).await;
    assert_eq!(status, 401, "the code is spent: {spent}");
    let (status, wrong) = call(
        &app,
        "POST",
        "/auth/mfa/verify",
        "x",
        finish(&held, "000000"),
    )
    .await;
    assert_eq!(status, 401, "{wrong}");
    let (status, session) = call(
        &app,
        "POST",
        "/auth/mfa/verify",
        "x",
        finish(&held, "abcde-fghij"),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["userId"], "usr_ana");
    assert_eq!(session["token"], "dev:usr_ana");

    // A magic link: the same hold.
    let link = serde_json::json!({ "token": "ml_ana_link" });
    let (status, held) = call(&app, "POST", "/auth/magic-link/verify", "x", link).await;
    assert_eq!(status, 200, "{held}");
    assert_held(&held);
    let (status, session) = call(
        &app,
        "POST",
        "/auth/mfa/verify",
        "x",
        finish(&held, "klmno-pqrst"),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["userId"], "usr_ana");

    // A user without TOTP gets the session at once, in the shape it always had.
    let body = serde_json::json!({ "email": "bob@example.com", "code": "111111" });
    let (status, session) = call(&app, "POST", "/auth/code/verify", "x", body).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["totpRequired"], false, "{session}");
    assert!(
        session["token"]
            .as_str()
            .is_some_and(|t| t.starts_with("dev:")),
        "{session}"
    );
    assert!(
        session["refreshToken"]
            .as_str()
            .is_some_and(|t| t.starts_with("rt_")),
        "{session}"
    );
    assert_eq!(session["expiresIn"], 900);

    // A client that sends the authenticator (or a recovery) code with the sign-in code still
    // gets the session in one request.
    let body = serde_json::json!({ "email": "ana@example.com", "code": "654321", "totpCode": "uvwxy-zabcd" });
    let (status, session) = call(&app, "POST", "/auth/code/verify", "x", body).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["token"], "dev:usr_ana", "{session}");
    assert!(session["pendingToken"].is_null(), "{session}");
}
