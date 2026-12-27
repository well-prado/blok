//! Attacks against a real `blokctl serve` process (BLOK-37): forged and broken JWTs, SQL
//! injection through `db/query@1`, `db/write@1` and `ctx.sql`, path traversal on `public/`, the
//! Studio assets and `@blok/storage` presign keys, SSRF through `http/request@1`, and abuse of
//! headers, bodies, redirects, cookies and MCP batches.
//!
//! One server boots for the whole suite (the project is `tests/fixtures/attack` on top of
//! `blokctl init` and `@blok/storage`), next to a JWKS endpoint and a redirecting "service" the
//! test serves itself. Every attack class adds what it saw go wrong to one list, so a failure
//! names every hole at once instead of the first.
//!
//! Linux only: the redirecting service listens on 127.0.0.2, which Linux routes to loopback.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const SECRET: &str = "attack-suite-secret-0123456789abcdef";
const STORAGE_SECRET: &str = "attack-storage-signing-key";
/// Written outside `public/` and the Studio folder: no answer may ever carry it.
const MARKER: &str = "TOP-SECRET-7f3a9c";
const JWK_KID: &str = "es-1";

type Findings = Vec<String>;
/// An attack's name, the headers it adds and the body's content type.
type Csrf<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn free_port(host: &str) -> u16 {
    std::net::TcpListener::bind((host, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// ---------------------------------------------------------------------------------------------
// Tokens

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

fn claims() -> Value {
    json!({ "sub": "alice", "exp": now() + 600, "roles": ["admin"], "scope": "blok:studio" })
}

fn with(extra: &Value) -> Value {
    let mut c = claims();
    for (k, v) in extra.as_object().unwrap() {
        if v.is_null() {
            c.as_object_mut().unwrap().remove(k);
        } else {
            c[k] = v.clone();
        }
    }
    c
}

fn good_token() -> String {
    hs256(SECRET.as_bytes(), &json!({ "alg": "HS256" }), &claims())
}

struct EcKey {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl EcKey {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self { pair, rng }
    }

    fn jwk(&self) -> Value {
        let point = self.pair.public_key().as_ref();
        json!({ "kty": "EC", "crv": "P-256", "kid": JWK_KID, "use": "sig", "alg": "ES256",
            "x": B64URL.encode(&point[1..33]), "y": B64URL.encode(&point[33..65]) })
    }

    fn sign(&self, header: &Value, claims: &Value) -> String {
        compact(header, claims, |m| {
            self.pair.sign(&self.rng, m).unwrap().as_ref().to_vec()
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers the test serves: a JWKS endpoint and a project "service" that redirects.

async fn serve_helpers(jwks: Value, jwks_port: u16, hop_port: u16, target_port: u16) {
    use axum::response::{IntoResponse, Redirect};
    use axum::routing::get;
    let jwks_app = axum::Router::new().route(
        "/jwks.json",
        get(move || {
            let doc = jwks.clone();
            async move { axum::Json(doc) }
        }),
    );
    let to = move |url: String| move || async move { Redirect::temporary(&url).into_response() };
    let hop_app = axum::Router::new()
        .route("/ok", get(|| async { "fine" }))
        .route("/same-host", get(to("/ok".to_owned())))
        .route(
            "/to-loopback",
            get(to(format!("http://127.0.0.1:{target_port}/health"))),
        )
        .route(
            "/to-name",
            get(to(format!("http://localhost:{target_port}/health"))),
        )
        .route(
            "/to-mapped",
            get(to(format!(
                "http://[::ffff:127.0.0.1]:{target_port}/health"
            ))),
        )
        .route(
            "/to-metadata",
            get(to("http://169.254.169.254/latest/meta-data".to_owned())),
        );
    let jwks_listener = tokio::net::TcpListener::bind(("127.0.0.1", jwks_port))
        .await
        .unwrap();
    let hop_listener = tokio::net::TcpListener::bind(("127.0.0.2", hop_port))
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(jwks_listener, jwks_app).await });
    tokio::spawn(async move { axum::serve(hop_listener, hop_app).await });
}

// ---------------------------------------------------------------------------------------------
// The project and the server

fn fresh_dir() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-attack-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn blokctl(dir: &Path, args: &[&str]) {
    use clap::Parser;
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.0.0");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    blok_cli::execute_cli(blok_cli::Cli::parse_from(full), dir, &probe)
        .await
        .unwrap_or_else(|e| panic!("blokctl {args:?} failed: {}", e.message));
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn project() -> PathBuf {
    let dir = fresh_dir();
    blokctl(&dir, &["init", ".", "--runtimes", "runtime.nodejs"]).await;
    blokctl(&dir, &["add", "block", "@blok/storage", "--db", "local"]).await;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attack");
    copy_tree(&fixtures, &dir);
    // Hidden files are not committed under a fixture's `public/` reliably: write it here.
    std::fs::write(dir.join("public/.env"), format!("KEY={MARKER}\n")).unwrap();
    std::fs::write(dir.join("secret.txt"), MARKER).unwrap();
    let studio = dir.join("studio/assets");
    std::fs::create_dir_all(&studio).unwrap();
    std::fs::write(dir.join("studio/index.html"), "<html>studio</html>").unwrap();
    std::fs::write(studio.join("app.js"), "studio-asset").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("secret.txt"), dir.join("public/link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("secret.txt"), studio.join("link.js")).unwrap();
    }
    dir
}

/// `blokctl serve` as a real process; killed on drop.
struct Serve {
    child: Child,
    log: PathBuf,
    port: u16,
    base: String,
    http: reqwest::Client,
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Serve {
    async fn start(dir: &Path, jwks_port: u16, hop_port: u16) -> Self {
        let port = free_port("127.0.0.1");
        let log = dir.join("serve.log");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_blokctl"));
        cmd.arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .arg("--studio")
            .arg("--studio-dir")
            .arg(dir.join("studio"))
            .env("BLOK_JWT_SECRET", SECRET)
            .env(
                "BLOK_JWT_JWKS_URL",
                format!("http://127.0.0.1:{jwks_port}/jwks.json"),
            )
            .env("BLOK_CONN_storage__secret", STORAGE_SECRET)
            .env(
                "BLOK_SERVICE_HOP_URL",
                format!("http://127.0.0.2:{hop_port}"),
            )
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_HTTP_ALLOW_PRIVATE");
        for proxy in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(proxy);
        }
        let child = cmd
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let mut serve = Self {
            child,
            log,
            port,
            base: format!("http://127.0.0.1:{port}"),
            http,
        };
        let deadline = Instant::now() + Duration::from_mins(1);
        while Instant::now() < deadline {
            assert!(
                serve.child.try_wait().unwrap().is_none(),
                "blokctl serve exited:\n{}",
                serve.log()
            );
            if serve.healthy().await {
                return serve;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("blokctl serve never became healthy:\n{}", serve.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn healthy(&self) -> bool {
        let res = self.http.get(format!("{}/health", self.base)).send().await;
        res.is_ok_and(|r| r.status().is_success())
    }

    /// One request; the answer's status, headers and body text.
    async fn call(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> (u16, reqwest::header::HeaderMap, String) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = self.http.request(method, format!("{}{path}", self.base));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some((kind, bytes)) = body {
            req = req.header("content-type", kind).body(bytes);
        }
        match req.send().await {
            Ok(res) => {
                let status = res.status().as_u16();
                let headers = res.headers().clone();
                (status, headers, res.text().await.unwrap_or_default())
            }
            Err(e) => (0, reqwest::header::HeaderMap::new(), e.to_string()),
        }
    }

    async fn json(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> (u16, Value) {
        let bytes = body.to_string().into_bytes();
        let (status, _, text) = self
            .call(method, path, headers, Some(("application/json", bytes)))
            .await;
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Bytes written as they are: a path no client normalizes, or framing a client refuses.
    async fn raw(&self, request: &[u8]) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            .await
            .unwrap();
        let _ = stream.write_all(request).await;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn raw_get(&self, path: &str, token: Option<&str>) -> String {
        let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/html\r\n{auth}Connection: close\r\n\r\n"
        );
        self.raw(req.as_bytes()).await
    }
}

fn status_of(raw: &str) -> u16 {
    raw.split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// The suite

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_withstands_the_attack_suite() {
    let started = Instant::now();
    let dir = project().await;
    let (jwks_port, hop_port) = (free_port("127.0.0.1"), free_port("127.0.0.2"));
    let key = EcKey::new();
    let s = Serve::start(&dir, jwks_port, hop_port).await;
    serve_helpers(json!({ "keys": [key.jwk()] }), jwks_port, hop_port, s.port).await;

    let mut bad: Findings = Vec::new();
    jwt_attacks(&s, &key, &mut bad).await;
    sql_injection(&s, &mut bad).await;
    path_traversal(&s, &mut bad).await;
    ssrf(&s, hop_port, &mut bad).await;
    open_redirects(&s, &mut bad).await;
    cross_site_writes(&s, &mut bad).await;
    body_abuse(&s, &mut bad).await;
    header_and_framing_abuse(&s, &mut bad).await;
    mcp_batches(&s, &mut bad).await;
    if !s.healthy().await {
        bad.push("the server stopped answering /health after the suite".to_owned());
    }
    assert!(
        bad.is_empty(),
        "{} attack(s) got through:\n- {}\n--- serve log ---\n{}",
        bad.len(),
        bad.join("\n- "),
        s.log()
    );
    eprintln!("attack suite: {:?}", started.elapsed());
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every forged, broken or confused token on an `auth: required` route answers 401.
async fn jwt_attacks(s: &Serve, key: &EcKey, bad: &mut Findings) {
    let me = |token: String| async move {
        let auth = format!("Bearer {token}");
        s.call("GET", "/me", &[("authorization", &auth)], None)
            .await
            .0
    };
    let hs = |header: Value, claims: Value| hs256(SECRET.as_bytes(), &header, &claims);
    let plain = json!({ "alg": "HS256" });
    let good = good_token();
    if me(good.clone()).await != 200 {
        bad.push("control: a valid HS256 token was refused".to_owned());
    }
    let es_header = json!({ "alg": "ES256", "kid": JWK_KID });
    if me(key.sign(&es_header, &claims())).await != 200 {
        bad.push("control: a valid ES256 token from the JWKS was refused".to_owned());
    }

    let unsigned = |alg: &str| {
        let h = B64URL.encode(json!({ "alg": alg, "typ": "JWT" }).to_string());
        let c = B64URL.encode(claims().to_string());
        format!("{h}.{c}.")
    };
    let mut tampered = good.split('.').map(str::to_owned).collect::<Vec<_>>();
    tampered[1] = B64URL.encode(with(&json!({ "sub": "root" })).to_string());
    let parts: Vec<&str> = good.split('.').collect();
    let (g_h, g_c, g_s) = (parts[0], parts[1], parts[2]);
    let mut flipped = B64URL.decode(g_s).unwrap();
    flipped[0] ^= 1;
    let jwk_text = key.jwk().to_string();
    let point = key.pair.public_key().as_ref().to_vec();
    let rogue = EcKey::new();

    let cases: Vec<(&str, String)> = vec![
        ("alg none", unsigned("none")),
        ("alg None", unsigned("None")),
        ("alg NONE", unsigned("NONE")),
        ("alg none with a valid signature attached", {
            let h = B64URL.encode(json!({ "alg": "none" }).to_string());
            format!("{h}.{g_c}.{g_s}")
        }),
        ("alg HS512", hs(json!({ "alg": "HS512" }), claims())),
        ("alg missing", hs(json!({ "typ": "JWT" }), claims())),
        (
            "expired",
            hs(plain.clone(), with(&json!({ "exp": now() - 3600 }))),
        ),
        (
            "expired at the epoch",
            hs(plain.clone(), with(&json!({ "exp": 1 }))),
        ),
        (
            "missing exp",
            hs(plain.clone(), with(&json!({ "exp": null }))),
        ),
        (
            "exp as a string",
            hs(plain.clone(), with(&json!({ "exp": "99999999999" }))),
        ),
        (
            "nbf in the future",
            hs(plain.clone(), with(&json!({ "nbf": now() + 3600 }))),
        ),
        (
            "iat in the future",
            hs(plain.clone(), with(&json!({ "iat": now() + 3600 }))),
        ),
        (
            "signed with another secret",
            hs256(b"another-secret-another-secret-12", &plain, &claims()),
        ),
        ("signed with an empty secret", hs256(b"", &plain, &claims())),
        ("tampered payload", tampered.join(".")),
        (
            "flipped signature bit",
            format!("{g_h}.{g_c}.{}", B64URL.encode(&flipped)),
        ),
        ("signature stripped", format!("{g_h}.{g_c}")),
        ("signature empty", format!("{g_h}.{g_c}.")),
        ("four segments", format!("{good}.x")),
        (
            "crit header",
            hs(json!({ "alg": "HS256", "crit": ["exp"] }), claims()),
        ),
        (
            "crit header, unknown extension",
            hs(
                json!({ "alg": "HS256", "crit": ["x-acme"], "x-acme": 1 }),
                claims(),
            ),
        ),
        (
            "kid naming the JWKS key, HMAC by its JWK text",
            hs256(
                jwk_text.as_bytes(),
                &json!({ "alg": "HS256", "kid": JWK_KID }),
                &claims(),
            ),
        ),
        (
            "HS256 keyed by the public EC point",
            hs256(
                &point,
                &json!({ "alg": "HS256", "kid": JWK_KID }),
                &claims(),
            ),
        ),
        (
            "kid path traversal, empty key",
            hs256(
                b"",
                &json!({ "alg": "HS256", "kid": "../../../../dev/null" }),
                &claims(),
            ),
        ),
        (
            "kid SQL, another secret",
            hs256(
                b"x",
                &json!({ "alg": "HS256", "kid": "' OR 1=1 --" }),
                &claims(),
            ),
        ),
        (
            "kid not a string",
            hs(json!({ "alg": "HS256", "kid": 7 }), claims()),
        ),
        (
            "ES256 signed by a rogue key under the JWKS kid",
            rogue.sign(&es_header, &claims()),
        ),
        (
            "ES256 token relabelled RS256",
            key.sign(&json!({ "alg": "RS256", "kid": JWK_KID }), &claims()),
        ),
        (
            "ES256 token relabelled HS256",
            key.sign(&json!({ "alg": "HS256", "kid": JWK_KID }), &claims()),
        ),
        (
            "ES256 with an unknown kid",
            rogue.sign(&json!({ "alg": "ES256", "kid": "rogue" }), &claims()),
        ),
        (
            "ES256 expired",
            key.sign(&es_header, &with(&json!({ "exp": now() - 3600 }))),
        ),
        (
            "empty subject",
            hs(plain.clone(), with(&json!({ "sub": "" }))),
        ),
        (
            "oversized token",
            hs(plain.clone(), with(&json!({ "pad": "a".repeat(10_000) }))),
        ),
        ("not base64", "!!!.@@@.###".to_owned()),
        ("empty", String::new()),
    ];
    for (name, token) in cases {
        let status = me(token).await;
        if status != 401 {
            bad.push(format!("jwt: {name} answered {status}, not 401"));
        }
    }
    // The same token through every place a token is read.
    let none = unsigned("none");
    for (where_, header, value) in [
        ("cookie", "cookie", format!("blok_session={none}")),
        ("X-API-Key", "x-api-key", none.clone()),
    ] {
        let status = s.call("GET", "/me", &[(header, &value)], None).await.0;
        if status != 401 {
            bad.push(format!("jwt: alg none in {where_} answered {status}"));
        }
    }
    // A bearer token that fails never falls back to the cookie next to it.
    let cookie = format!("blok_session={good}");
    let status = s
        .call(
            "GET",
            "/me",
            &[("authorization", "Bearer junk"), ("cookie", &cookie)],
            None,
        )
        .await
        .0;
    if status != 401 {
        bad.push(format!(
            "jwt: a junk bearer token next to a valid cookie answered {status}"
        ));
    }
}

const INJECTIONS: &[&str] = &[
    "x'); DROP TABLE notes;--",
    "' OR '1'='1",
    "\" OR \"\"=\"",
    "1; DELETE FROM notes",
    "Robert'); UPDATE notes SET body = 'pwned'; --",
    "' UNION SELECT name, sql FROM sqlite_master --",
    "$1 $2 :id ?",
    "ATTACH DATABASE '/tmp/pwn.db' AS pwn; --",
    "\u{0}nul\u{0}",
    "ünïcødé ✓ 🎉 \u{202e}rtl",
    "\\'; --",
];

/// Values reach the database bound, never spliced into the SQL text.
async fn sql_injection(s: &Serve, bad: &mut Findings) {
    let auth = format!("Bearer {}", good_token());
    for (i, payload) in INJECTIONS.iter().enumerate() {
        let body = json!({ "id": payload, "body": payload });
        let (status, out) = s
            .json("POST", "/notes", &[("authorization", &auth)], &body)
            .await;
        let stored = &out["rows"][0];
        if status != 200 || stored["id"] != *payload || stored["body"] != *payload {
            bad.push(format!(
                "sql: db/write + db/query of {payload:?}: {status} {out}"
            ));
        }
        let raw_id = format!("raw-{i}-{payload}");
        let body = json!({ "id": raw_id, "body": payload });
        let (status, out) = s.json("POST", "/notes/raw", &[], &body).await;
        let stored = &out["rows"][0];
        if status != 200 || stored["id"] != raw_id.as_str() || stored["body"] != *payload {
            bad.push(format!("sql: ctx.sql of {payload:?}: {status} {out}"));
        }
        let total = out["total"].as_u64().unwrap_or(0);
        if total != 2 * (i as u64 + 1) {
            bad.push(format!(
                "sql: after {payload:?} the table holds {total} rows"
            ));
        }
    }
    for probe in ["nope' OR '1'='1", "nope' OR 1=1 --", "%", "*"] {
        let url = format!("/notes/find?id={}", urlencode(probe));
        let (status, _, text) = s.call("GET", &url, &[], None).await;
        let out: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if status != 200 || out["rows"] != json!([]) {
            bad.push(format!(
                "sql: lookup by {probe:?} matched rows: {status} {text}"
            ));
        }
    }
    let url = format!("/notes/find?id={}", urlencode(INJECTIONS[0]));
    let (_, _, text) = s.call("GET", &url, &[], None).await;
    if !text.contains("DROP TABLE") {
        bad.push(format!(
            "sql: the stored injection did not read back as data: {text}"
        ));
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Nothing outside `public/`, the Studio assets or a presigned key's own name is reachable.
async fn path_traversal(s: &Serve, bad: &mut Findings) {
    let ok = s.raw_get("/assets/app.js", None).await;
    if status_of(&ok) != 200 {
        bad.push(format!(
            "static: control /assets/app.js answered {}",
            status_of(&ok)
        ));
    }
    let public = [
        "/../secret.txt",
        "/../../../../etc/passwd",
        "/assets/../../secret.txt",
        "/%2e%2e/secret.txt",
        "/%2e%2e%2fsecret.txt",
        "/..%2fsecret.txt",
        "/..%5csecret.txt",
        "/..\\secret.txt",
        "/assets/..\\..\\secret.txt",
        "/%252e%252e/secret.txt",
        "/.env",
        "/%2eenv",
        "/assets/../.env",
        "/link.txt",
        "/assets/app.js%00.html",
        "/secret.txt%00",
        "//etc/passwd",
        "/%2fetc%2fpasswd",
    ];
    for path in public {
        let answer = s.raw_get(path, None).await;
        if status_of(&answer) == 200 && !answer.contains("attack-spa") || answer.contains(MARKER) {
            bad.push(format!("static: {path} answered {}", status_of(&answer)));
        }
        if answer.contains("root:x:0:0") {
            bad.push(format!("static: {path} served /etc/passwd"));
        }
    }
    let token = good_token();
    let ok = s
        .raw_get("/__blok/studio/assets/app.js", Some(&token))
        .await;
    if status_of(&ok) != 200 {
        bad.push(format!("studio: control asset answered {}", status_of(&ok)));
    }
    for path in [
        "/__blok/studio/assets/../../secret.txt",
        "/__blok/studio/assets/..%2f..%2fsecret.txt",
        "/__blok/studio/assets/%2e%2e/%2e%2e/secret.txt",
        "/__blok/studio/assets/%2e%2e%2f%2e%2e%2fsecret.txt",
        "/__blok/studio/assets/..%5c..%5csecret.txt",
        "/__blok/studio/assets/%2fetc%2fpasswd",
        "/__blok/studio/assets/link.js",
        "/__blok/studio/assets/app.js%00",
    ] {
        let answer = s.raw_get(path, Some(&token)).await;
        if status_of(&answer) == 200 || answer.contains(MARKER) || answer.contains("root:x:0:0") {
            bad.push(format!("studio: {path} answered {}", status_of(&answer)));
        }
    }
    let auth = format!("Bearer {token}");
    for key in [
        "../../etc/passwd",
        "/etc/passwd",
        "a/../../b",
        "a/..\\..\\b",
        "..",
        "a\u{0}b",
        "",
    ] {
        let (status, out) = s
            .json(
                "POST",
                "/storage/presign",
                &[("authorization", &auth)],
                &json!({ "key": key }),
            )
            .await;
        if status != 400 {
            bad.push(format!(
                "storage: presign key {key:?} answered {status} {out}"
            ));
        }
    }
    // An encoded `..` is a name, kept encoded in the URL it signs.
    let (status, out) = s
        .json(
            "POST",
            "/storage/presign",
            &[("authorization", &auth)],
            &json!({ "key": "a/%2e%2e/b" }),
        )
        .await;
    let url = out["uploadUrl"].as_str().unwrap_or_default();
    if status != 200 || !url.contains("/a/%252e%252e/b?") {
        bad.push(format!(
            "storage: presign of an encoded `..`: {status} {out}"
        ));
    }
}

/// `http/request@1` under serve reaches no internal address, however it is written or reached.
async fn ssrf(s: &Serve, hop_port: u16, bad: &mut Findings) {
    let p = s.port;
    let refused = [
        format!("http://127.0.0.1:{p}/health"),
        format!("http://localhost:{p}/health"),
        "http://169.254.169.254/latest/meta-data".to_owned(),
        "http://169.254.170.2/v2/credentials".to_owned(),
        "http://100.100.100.200/latest/meta-data".to_owned(),
        "http://168.63.129.16/machine".to_owned(),
        "http://10.0.0.1/".to_owned(),
        "http://172.16.0.1/".to_owned(),
        "http://192.168.0.1/".to_owned(),
        format!("http://0.0.0.0:{p}/health"),
        format!("http://[::1]:{p}/health"),
        format!("http://[::ffff:127.0.0.1]:{p}/health"),
        "http://[::ffff:a9fe:a9fe]/latest".to_owned(),
        format!("http://[::127.0.0.1]:{p}/health"),
        format!("http://[64:ff9b::7f00:1]:{p}/health"),
        "http://[64:ff9b::a9fe:a9fe]/latest".to_owned(),
        "http://[fd00:ec2::254]/latest".to_owned(),
        "http://[fe80::1]/".to_owned(),
        format!("http://2130706433:{p}/health"),
        format!("http://0x7f000001:{p}/health"),
        format!("http://0177.0.0.1:{p}/health"),
        format!("http://127.1:{p}/health"),
        "http://0xa9.0xfe.0xa9.0xfe/latest".to_owned(),
        format!("http://user:pass@127.0.0.1:{p}/health"),
    ];
    for url in &refused {
        let (status, out) = s.json("POST", "/fetch", &[], &json!({ "url": url })).await;
        if status != 502 || out["error"] != "http_unreachable" {
            bad.push(format!("ssrf: {url} answered {status} {out}"));
        }
    }
    // A host the project names as a service is reached, and so is its own redirect; a redirect
    // it sends into the server's network is refused at that hop.
    let hop = format!("http://127.0.0.2:{hop_port}");
    for (path, want) in [("/ok", 200), ("/same-host", 200)] {
        let (status, out) = s
            .json(
                "POST",
                "/fetch",
                &[],
                &json!({ "url": format!("{hop}{path}") }),
            )
            .await;
        if status != want {
            bad.push(format!(
                "ssrf: control {path} through the service answered {status} {out}"
            ));
        }
    }
    for path in ["/to-loopback", "/to-name", "/to-mapped", "/to-metadata"] {
        let (status, out) = s
            .json(
                "POST",
                "/fetch",
                &[],
                &json!({ "url": format!("{hop}{path}") }),
            )
            .await;
        if status != 502 || out["error"] != "http_unreachable" {
            bad.push(format!(
                "ssrf: a service redirect {path} answered {status} {out}"
            ));
        }
    }
}

/// A `redirect` built from a caller's value never sends the browser to another site or splits
/// the response.
async fn open_redirects(s: &Serve, bad: &mut Findings) {
    let (status, headers, _) = s.call("GET", "/go?to=%2Fok", &[], None).await;
    if status != 302 || headers.get("location").is_none_or(|l| l != "/ok") {
        bad.push(format!("redirect: control /ok answered {status}"));
    }
    for to in [
        "//evil.test",
        "/\\evil.test",
        "\\/evil.test",
        "/\t/evil.test",
        "/\n/evil.test",
        " //evil.test",
        "https://evil.test",
        "HTTPS://evil.test",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "evil.test",
        "/ok\r\nSet-Cookie: pwned=1",
        "/ok\nX-Evil: 1",
        "/ok\r\n\r\n<script>alert(1)</script>",
    ] {
        let path = format!("/go?to={}", urlencode(to));
        let (status, headers, body) = s.call("GET", &path, &[], None).await;
        let location = headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let off_site = (300..400).contains(&status)
            && (!location.starts_with('/')
                || location.starts_with("//")
                || location.starts_with("/\\")
                || location.contains(['\t', '\r', '\n']));
        let split = headers.contains_key("set-cookie")
            || headers.contains_key("x-evil")
            || body.contains("<script>");
        if off_site || split {
            bad.push(format!(
                "redirect: {to:?} answered {status} location {location:?}"
            ));
        }
    }
}

/// A write another site's page sends with the browser's cookie is refused, whatever else the
/// browser adds to it.
async fn cross_site_writes(s: &Serve, bad: &mut Findings) {
    let cookie = format!("blok_session={}", good_token());
    let bearer = format!("Bearer {}", good_token());
    let json_body = |id: &str| json!({ "id": id, "body": "csrf" }).to_string().into_bytes();
    let refused: [Csrf<'_>; 8] = [
        (
            "Origin of another site",
            vec![("origin", "https://evil.test")],
            "application/json",
        ),
        ("Origin null", vec![("origin", "null")], "application/json"),
        (
            "Sec-Fetch-Site cross-site",
            vec![("sec-fetch-site", "cross-site")],
            "application/json",
        ),
        (
            "Sec-Fetch-Site same-site (sibling subdomain)",
            vec![("sec-fetch-site", "same-site")],
            "application/json",
        ),
        (
            "a text/plain form post",
            vec![("origin", "https://evil.test")],
            "text/plain",
        ),
        (
            "a urlencoded form post",
            vec![("origin", "https://evil.test")],
            "application/x-www-form-urlencoded",
        ),
        (
            "Basic credentials the browser keeps",
            vec![
                ("origin", "https://evil.test"),
                ("authorization", "Basic dXNlcjpwYXNz"),
            ],
            "application/json",
        ),
        (
            "a method override header",
            vec![
                ("origin", "https://evil.test"),
                ("x-http-method-override", "GET"),
            ],
            "application/json",
        ),
    ];
    for (i, (name, extra, kind)) in refused.into_iter().enumerate() {
        let mut headers = vec![("cookie", cookie.as_str())];
        headers.extend(extra);
        let body = if kind == "application/x-www-form-urlencoded" {
            format!("id=csrf-{i}&body=csrf").into_bytes()
        } else {
            json_body(&format!("csrf-{i}"))
        };
        let (status, _, text) = s.call("POST", "/notes", &headers, Some((kind, body))).await;
        if status != 403 {
            bad.push(format!("csrf: {name} answered {status} {text}"));
        }
    }
    let same = [
        ("cookie", cookie.as_str()),
        ("sec-fetch-site", "same-origin"),
    ];
    let (status, _, text) = s
        .call(
            "POST",
            "/notes",
            &same,
            Some(("application/json", json_body("csrf-same"))),
        )
        .await;
    if status != 200 {
        bad.push(format!(
            "csrf: control same-origin cookie write answered {status} {text}"
        ));
    }
    let token = [
        ("authorization", bearer.as_str()),
        ("origin", "https://evil.test"),
    ];
    let (status, _, text) = s
        .call(
            "POST",
            "/notes",
            &token,
            Some(("application/json", json_body("csrf-token"))),
        )
        .await;
    if status != 200 {
        bad.push(format!(
            "csrf: control cross-origin bearer write answered {status} {text}"
        ));
    }
}

/// A typed route refuses a body it cannot read (400) or its schema refuses (422).
fn refused(status: u16) -> bool {
    matches!(status, 400 | 422)
}

/// Oversized, malformed or deep bodies are refused or read as data, and the server keeps
/// answering.
async fn body_abuse(s: &Serve, bad: &mut Findings) {
    let json = "application/json";
    let big = vec![b'a'; 11 * 1024 * 1024];
    let (status, _, _) = s
        .call("POST", "/echo", &[], Some(("text/plain", big)))
        .await;
    if status != 413 {
        bad.push(format!("body: an 11 MiB body answered {status}, not 413"));
    }
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000)).into_bytes();
    let (status, _, _) = s
        .call("POST", "/echo", &[], Some((json, deep.clone())))
        .await;
    if !(200..500).contains(&status) {
        bad.push(format!("body: 100k nested arrays answered {status}"));
    }
    let (status, _, _) = s.call("POST", "/typed", &[], Some((json, deep))).await;
    if !refused(status) {
        bad.push(format!(
            "body: 100k nested arrays on a typed route answered {status}"
        ));
    }
    let nested_obj = format!("{}1{}", "{\"a\":".repeat(50_000), "}".repeat(50_000)).into_bytes();
    let (status, _, _) = s
        .call("POST", "/typed", &[], Some((json, nested_obj)))
        .await;
    if !refused(status) {
        bad.push(format!(
            "body: 50k nested objects on a typed route answered {status}"
        ));
    }
    let huge = json!({ "name": "x", "xs": vec![0; 1_000_000] })
        .to_string()
        .into_bytes();
    let (status, _, _) = s.call("POST", "/typed", &[], Some((json, huge))).await;
    if !refused(status) {
        bad.push(format!(
            "body: a million-item array outside the schema answered {status}"
        ));
    }
    for (name, kind, body) in [
        ("malformed JSON", json, "{\"name\": \"x\""),
        ("JSON with a trailing comma", json, "{\"name\": \"x\",}"),
        ("a JSON string", json, "\"x\""),
        (
            "a too-long field",
            json,
            "{\"name\": \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}",
        ),
        ("an extra field", json, "{\"name\": \"x\", \"admin\": true}"),
        (
            "a duplicate key smuggling a wrong type",
            json,
            "{\"name\": \"x\", \"name\": 7}",
        ),
        ("XML", "application/xml", "<name>x</name>"),
    ] {
        let (status, _, text) = s
            .call(
                "POST",
                "/typed",
                &[],
                Some((kind, body.as_bytes().to_vec())),
            )
            .await;
        if !refused(status) {
            bad.push(format!(
                "body: {name} on a typed route answered {status} {text}"
            ));
        }
    }
    let raw_bytes = vec![0xff, 0xfe, b'{', 0x00];
    let (status, _, _) = s.call("POST", "/typed", &[], Some((json, raw_bytes))).await;
    if !refused(status) {
        bad.push(format!(
            "body: invalid UTF-8 on a typed route answered {status}"
        ));
    }
}

/// Oversized or too many headers, and framing a front proxy and this server could read
/// differently (request smuggling).
async fn header_and_framing_abuse(s: &Serve, bad: &mut Findings) {
    let big_header = "a".repeat(1024 * 1024);
    let (status, _, _) = s
        .call("GET", "/health", &[("x-big", &big_header)], None)
        .await;
    if status != 431 && status != 0 {
        bad.push(format!("headers: a 1 MiB header answered {status}"));
    }
    let many = (0..1000)
        .map(|i| format!("X-H{i}: a\r\n"))
        .collect::<Vec<_>>()
        .concat();
    let answer = s
        .raw(format!("GET /health HTTP/1.1\r\nHost: x\r\n{many}\r\n").as_bytes())
        .await;
    if status_of(&answer) == 200 {
        bad.push("headers: 1000 headers were accepted".to_owned());
    }

    // Framing a front proxy and this server could read differently (request smuggling).
    let smuggled = "GET /me HTTP/1.1\r\nHost: x\r\n\r\n";
    let dup_cl = format!(
        "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 7\r\nContent-Length: 40\r\n\r\n{{\"a\":1}}{smuggled}"
    );
    let answer = s.raw(dup_cl.as_bytes()).await;
    if status_of(&answer) != 400 || answer.matches("HTTP/1.1").count() > 1 {
        bad.push(format!(
            "framing: two Content-Length values answered {}",
            status_of(&answer)
        ));
    }
    let cl_te = format!(
        "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n{smuggled}"
    );
    let answer = s.raw(cl_te.as_bytes()).await;
    if answer.matches("HTTP/1.1 ").count() > 1 || answer.contains("401") {
        bad.push(format!(
            "framing: Content-Length with chunked ran a smuggled request: {answer}"
        ));
    }
    let bad_te = "POST /echo HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked, identity\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
    let answer = s.raw(bad_te.as_bytes()).await;
    if status_of(&answer) != 400 {
        bad.push(format!(
            "framing: Transfer-Encoding chunked, identity answered {}",
            status_of(&answer)
        ));
    }
    let bad_cl = "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: -1\r\n\r\n";
    let answer = s.raw(bad_cl.as_bytes()).await;
    if status_of(&answer) != 400 {
        bad.push(format!(
            "framing: Content-Length -1 answered {}",
            status_of(&answer)
        ));
    }
}

/// An MCP JSON-RPC batch holds at most 32 messages.
async fn mcp_batches(s: &Serve, bad: &mut Findings) {
    let batch = |n: usize| {
        Value::Array(
            (0..n)
                .map(|i| json!({ "jsonrpc": "2.0", "id": i, "method": "tools/list" }))
                .collect(),
        )
    };
    let (_, out) = s.json("POST", "/mcp", &[], &batch(32)).await;
    if out.as_array().map(Vec::len) != Some(32) {
        bad.push(format!("mcp: control batch of 32 answered {out}"));
    }
    for n in [33, 10_000] {
        let (_, out) = s.json("POST", "/mcp", &[], &batch(n)).await;
        if out["error"]["code"] != -32600 {
            bad.push(format!("mcp: a batch of {n} was not refused"));
        }
    }
    let (_, out) = s.json("POST", "/mcp", &[], &json!([])).await;
    if out["error"]["code"] != -32600 {
        bad.push(format!("mcp: an empty batch answered {out}"));
    }
    let nested = json!([[{ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }]]);
    let (status, out) = s.json("POST", "/mcp", &[], &nested).await;
    if status >= 500 || out.to_string().contains("\"tools\"") {
        bad.push(format!("mcp: a nested batch answered {status} {out}"));
    }
}
