//! Connected accounts (BLOK-414) and stored connections (BLOK-415) on real `blokctl serve`
//! processes: two replicas share an account whose tokens last seconds and whose refresh tokens
//! work once, a key is swapped without a restart, and a withdrawn consent ends in a state, not
//! in a loop. On `SQLite`; on Postgres with `BLOK_TEST_POSTGRES_URL` (a login that may CREATE
//! DATABASE).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_http::sign_jwt_hs256;
use blok_store_sql::ScratchDatabase;
use reqwest::Client;
use serde_json::{Value, json};

const JWT: &str = "accounts-test-secret-0123456789abcdef";
const VAULT: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=";
/// Seconds an access token lasts here: an hour of the real ones.
const LIFE: u64 = 8;

/// The provider and the mail service behind it.
#[derive(Default)]
struct Provider {
    base: String,
    issued: usize,
    refresh: BTreeSet<String>,
    access: BTreeMap<String, Instant>,
    withdrawn: bool,
    /// Refresh tokens that came a second time.
    reused: usize,
    refreshed: usize,
    /// Every `Authorization` the mail service saw that it refused.
    refused: usize,
}

type Shared = Arc<Mutex<Provider>>;

async fn provider() -> Shared {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let shared = Shared::default();
    shared.lock().unwrap().base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/token", post(token))
        .route("/boxes", get(boxes))
        .route("/inbox", get(inbox))
        .with_state(Arc::clone(&shared));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    shared
}

fn query_of(url: &str) -> BTreeMap<String, String> {
    let url = reqwest::Url::parse(url).unwrap();
    url.query_pairs().into_owned().collect()
}

async fn token(State(shared): State<Shared>, body: String) -> (StatusCode, Json<Value>) {
    let form = query_of(&format!("http://form/?{body}"));
    // As slow as a real one: both replicas are inside at once.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut p = shared.lock().unwrap();
    assert_eq!(form["client_secret"], "client-secret-xyz");
    let good = match form["grant_type"].as_str() {
        "authorization_code" => form["code"] == "code-xyz" && form["code_verifier"].len() >= 43,
        "refresh_token" => {
            p.refreshed += 1;
            let known = p.refresh.remove(&form["refresh_token"]);
            p.reused += usize::from(!known && !p.withdrawn);
            known && !p.withdrawn
        }
        _ => false,
    };
    if !good {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        );
    }
    p.issued += 1;
    let (access, refresh) = (
        format!("access-xyz-{}", p.issued),
        format!("refresh-xyz-{}", p.issued),
    );
    p.access.insert(access.clone(), Instant::now());
    p.refresh.insert(refresh.clone());
    let answer = json!({
        "access_token": access, "refresh_token": refresh, "expires_in": LIFE, "scope": "mail.read",
    });
    (StatusCode::OK, Json(answer))
}

/// The mailboxes the person may pick from.
async fn boxes(headers: HeaderMap) -> Json<Value> {
    let known = headers["authorization"]
        .to_str()
        .unwrap()
        .starts_with("Bearer access-xyz-");
    assert!(known);
    Json(json!([{ "id": "b1", "name": "Sales" }, { "id": "b2", "name": "Help & <b>care</b>" }]))
}

async fn inbox(State(shared): State<Shared>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let mut p = shared.lock().unwrap();
    let given = headers.get("authorization").and_then(|v| v.to_str().ok());
    let token = given.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    let live = p
        .access
        .get(token)
        .is_some_and(|since| since.elapsed() < Duration::from_secs(LIFE));
    if !live || p.withdrawn {
        p.refused += 1;
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    (StatusCode::OK, Json(json!({ "unread": 3 })))
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn blokctl(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_blokctl"));
    cmd.arg("--cwd").arg(dir).args(args).stdin(Stdio::null());
    for name in ["DATABASE_URL", "BLOK_SECRETS_KEY", "BLOK_JWT_SECRET"] {
        cmd.env_remove(name);
    }
    cmd.env("HOME", dir.join("home"));
    cmd
}

fn run(cmd: &mut Command) -> (bool, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().unwrap();
    let text = [stdout, stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
    (status.success(), text.concat())
}

const MAIL: &str = r"
export default async function execute(input, ctx) {
  const { accessToken } = ctx.connections.mail;
  const res = await fetch(`${input.base}/inbox`, { headers: { authorization: `Bearer ${accessToken}` } });
  if (res.status === 401) throw Object.assign(new Error('the mail service refused the token'), { code: 'unauthorized' });
  return { unread: (await res.json()).unread, holds: Object.keys(ctx.connections.mail) };
}
";

const SHOW: &str = r"
export default async function execute(_input, ctx) {
  return { ends: ctx.connections.api.apiKey.slice(-3) };
}
";

/// An app with a node on the account `mail` and one on the stored connection `api`.
fn project(tag: &str, provider: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-accounts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let (ok, out) = run(&mut blokctl(
        &dir,
        &["init", ".", "--runtimes", "runtime.nodejs"],
    ));
    assert!(ok, "{out}");
    let string = json!({ "type": "string" });
    for (id, handle, code, input, output, errors) in [
        (
            "mail/count",
            "mail",
            MAIL,
            json!({ "base": string }),
            json!({ "unread": { "type": "integer" }, "holds": { "type": "array", "items": string } }),
            json!(["unauthorized"]),
        ),
        (
            "api/show",
            "api",
            SHOW,
            json!({}),
            json!({ "ends": string }),
            json!([]),
        ),
    ] {
        let name = id.split('/').next_back().unwrap();
        let (needs, gives) = (keys(&input), keys(&output));
        let contract = json!({
            "id": format!("{id}@1"), "description": "A node of the accounts test.",
            "input": { "type": "object", "additionalProperties": false, "required": needs, "properties": input },
            "output": { "type": "object", "additionalProperties": false, "required": gives, "properties": output },
            "errors": errors, "effects": ["http.read"],
            "connections": { handle: { "provider": handle } },
        });
        write(
            &dir,
            &format!("nodes/v1/{id}/{name}.contract.json"),
            &contract.to_string(),
        );
        write(&dir, &format!("nodes/v1/{id}/{name}.mjs"), code);
        let mut inputs = json!({});
        if handle == "mail" {
            inputs = json!({ "base": provider });
        }
        let workflow = json!({
            "$schema": "../../../../.blok/project-workflow.schema.json",
            "name": id, "version": "1.0.0", "description": "A route of the accounts test.",
            "trigger": { "http": { "method": "GET", "path": format!("/{id}"), "errors": { "unauthorized": 502 } } },
            "steps": [{ "name": "did", "node": format!("{id}@1"), "inputs": inputs, "connect": { handle: handle } }],
            "result": "${did}",
        });
        write(
            &dir,
            &format!("workflows/v1/{id}/{name}.json"),
            &workflow.to_string(),
        );
    }
    dir
}

fn keys(map: &Value) -> Vec<&String> {
    map.as_object().unwrap().keys().collect()
}

fn declare(dir: &Path, connections: &Value) {
    let path = dir.join("blok.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc["connections"] = connections.clone();
    std::fs::write(path, doc.to_string()).unwrap();
}

fn account(provider: &str) -> Value {
    json!({
        "client": "mail-app",
        "authorizeUrl": format!("{provider}/authorize"),
        "tokenUrl": format!("{provider}/token"),
        "scopes": ["mail.read"],
    })
}

struct Server {
    child: Child,
    base: String,
    log: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn free_port() -> u16 {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

impl Server {
    async fn start(dir: &Path, db: &str, name: &str) -> Self {
        let port = free_port();
        let log = dir.join(format!("{name}.log"));
        let secret = r#"{"mail-app":{"clientId":"app-1","clientSecret":"client-secret-xyz"}}"#;
        let child = blokctl(
            dir,
            &["serve", "--workers", "--studio", "--host", "127.0.0.1"],
        )
        .args(["--port", &port.to_string(), "--db", db])
        .env("BLOK_JWT_SECRET", JWT)
        .env("BLOK_SECRETS_KEY", VAULT)
        .env("BLOK_CONNECTIONS_JSON", secret)
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
        let mut server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
        };
        for _ in 0..300 {
            let ready = client().get(format!("{}/ready", server.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return server;
            }
            assert!(
                server.child.try_wait().unwrap().is_none(),
                "{}",
                server.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer:\n{}", server.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let res = client().get(format!("{}{path}", self.base)).send().await;
        let res = res.unwrap();
        (res.status().as_u16(), res.json().await.unwrap_or_default())
    }

    /// A call of the Studio's API, signed as `ana`.
    async fn studio(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let claims = json!({ "sub": "ana", "scope": "blok:studio" });
        let token = sign_jwt_hs256(JWT.as_bytes(), &claims);
        let url = format!("{}/__blok/api/v1/connections{path}", self.base);
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut call = client().request(method, url).bearer_auth(token);
        if !body.is_null() {
            call = call.json(&body);
        }
        let res = call.send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        for secret in ["-xyz", "sk_"] {
            assert!(!text.contains(secret), "{path} shows {secret}: {text}");
        }
        (status, serde_json::from_str(&text).unwrap_or_default())
    }

    async fn state(&self) -> String {
        let (status, body) = self.studio("GET", "/mail", Value::Null).await;
        assert_eq!(status, 200, "{body}");
        body["connection"]["state"].as_str().unwrap().to_owned()
    }

    /// Connects `mail` as a person with a browser would.
    async fn connect(&self) {
        let (status, body) = self.studio("POST", "/mail/connect", json!({})).await;
        assert_eq!(status, 200, "{body}");
        let sent = query_of(body["url"].as_str().unwrap());
        assert!(sent["redirect_uri"].starts_with(&self.base), "{sent:?}");
        come_back(&sent["redirect_uri"], &sent["state"]).await;
    }
}

/// The browser comes back from the provider: a page that says so, with nothing of the token.
async fn come_back(redirect_uri: &str, state: &str) {
    let url = format!("{redirect_uri}?code=code-xyz&state={state}");
    let res = client()
        .get(url)
        .header("accept-language", "pt-BR")
        .send()
        .await;
    let res = res.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.headers()["cache-control"], "no-store");
    let page = res.text().await.unwrap();
    assert!(page.contains("Conta mail conectada") && !page.contains("-xyz"));
}

/// The browser comes back, and the person picks the second mailbox on the page BLOK shows.
async fn pick(redirect_uri: &str, state: &str) {
    let get = |query: String| {
        let sent = client().get(format!("{redirect_uri}?{query}")).send();
        async move { sent.await.unwrap().text().await.unwrap() }
    };
    let page = get(format!("code=code-xyz&state={state}")).await;
    assert!(page.contains("Help &amp; &lt;b&gt;care&lt;/b&gt;</button>"));
    assert!(!page.contains("-xyz"), "{page}");
    let (_, rest) = page.split_once("name=\"state\" value=\"").unwrap();
    let (next, _) = rest.split_once('"').unwrap();
    assert_ne!(next, state);
    let page = get(format!("state={next}&choice=1")).await;
    assert!(page.contains("Account mail connected"), "{page}");
}

/// Steps on both replicas at once, for longer than three tokens last; none may fail.
async fn work_through_three_tokens(replicas: &[Server; 2], provider: &Shared) {
    let until = Instant::now() + Duration::from_secs(3 * LIFE);
    let mut workers = Vec::new();
    for server in replicas.iter().cycle().take(6) {
        let base = server.base.clone();
        workers.push(tokio::spawn(async move {
            let mut done = 0;
            while Instant::now() < until {
                let res = client().get(format!("{base}/mail/count")).send().await;
                let res = res.unwrap();
                let status = res.status().as_u16();
                assert_eq!(status, 200, "{}", res.text().await.unwrap());
                done += 1;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            done
        }));
    }
    let mut done = 0;
    for worker in workers {
        done += worker.await.unwrap();
    }
    let p = provider.lock().unwrap();
    assert!(done > 200, "{done} steps");
    assert_eq!(
        (p.refused, p.reused),
        (0, 0),
        "no ended token, no refresh token twice"
    );
    assert!((3..=5).contains(&p.refreshed), "{} renewals", p.refreshed);
}

async fn a_key_is_swapped_without_a_restart(replicas: &[Server; 2], within: Duration) {
    let [a, b] = replicas;
    let write = |key: &str| json!({ "fields": { "apiKey": key } });
    let (status, body) = a.studio("PUT", "/api", write("sk_old_one")).await;
    assert_eq!((status, &body["version"]), (200, &json!(1)), "{body}");
    // `api` was asked for before it existed at most by nobody: both replicas read it fresh.
    for server in replicas {
        assert_eq!(
            server.get("/api/show").await,
            (200, json!({ "ends": "one" }))
        );
    }
    let (_, body) = a.studio("PUT", "/api", write("sk_new_two")).await;
    assert_eq!(body["version"], 2);
    assert_eq!(
        a.get("/api/show").await.1["ends"],
        "two",
        "the replica that wrote it, at once"
    );
    let since = Instant::now();
    while b.get("/api/show").await.1["ends"] != "two" {
        assert!(
            since.elapsed() < within,
            "the other replica still has the old key"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, body) = b.studio("GET", "/api/versions", Value::Null).await;
    assert_eq!(body["versions"][0]["createdBy"], "studio:ana", "{body}");
    let (_, body) = b.studio("GET", "/api/reads", Value::Null).await;
    let versions: BTreeSet<i64> = body["reads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|read| read["version"].as_i64().unwrap())
        .collect();
    assert_eq!(versions, BTreeSet::from([1, 2]), "{body}");
    assert!(body["reads"][0]["step"].is_string(), "{body}");
    a_key_is_taken_away(replicas, within).await;
}

/// The new value stands on one replica and is gone from both once removed; its number goes on.
async fn a_key_is_taken_away(replicas: &[Server; 2], within: Duration) {
    let [a, b] = replicas;
    let (status, body) = a.studio("DELETE", "/api", Value::Null).await;
    assert_eq!((status, &body["error"]), (409, &json!("in_use")), "{body}");
    assert_eq!(body["usedBy"], json!(["workflows/api/show@1"]));
    let (status, body) = a.studio("DELETE", "/api?force=true", Value::Null).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(a.get("/api/show").await.0, 500);
    let since = Instant::now();
    while b.get("/api/show").await.0 == 200 {
        assert!(since.elapsed() < within, "the other replica still has it");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, body) = b.studio("GET", "/api", Value::Null).await;
    assert_eq!(body["connection"]["state"], "missing", "{body}");
    let again = json!({ "fields": { "apiKey": "sk_again_six" } });
    let (_, body) = a.studio("PUT", "/api", again).await;
    assert_eq!(body["version"], 3, "{body}");
}

async fn a_withdrawn_consent_shows(replicas: &[Server; 2], provider: &Shared) {
    let [a, b] = replicas;
    // Older than a minute a refused token is suspected; here its end comes first.
    provider.lock().unwrap().withdrawn = true;
    let since = Instant::now();
    while b.state().await != "reconnect" {
        assert!(since.elapsed() < Duration::from_secs(3 * LIFE));
        a.get("/mail/count").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let asked = provider.lock().unwrap().refreshed;
    for server in replicas {
        for _ in 0..10 {
            let (status, body) = server.get("/mail/count").await;
            assert!(status >= 400, "{body}");
            assert!(
                body.to_string().contains("account_needs_reconnect"),
                "{body}"
            );
        }
    }
    assert_eq!(
        provider.lock().unwrap().refreshed,
        asked,
        "nobody asks again"
    );
    provider.lock().unwrap().withdrawn = false;
    b.connect().await;
    assert_eq!(a.get("/mail/count").await.0, 200, "{}", a.log());
}

/// The caller hears 503 and no command; the log has the account and what connects it.
async fn nobody_connected(a: &Server) {
    let (status, body) = a.get("/mail/count").await;
    assert!(
        status == 503 && body["error"] == "account_not_connected",
        "{status} {body}"
    );
    assert!(!body.to_string().contains("blokctl"), "{body}");
    let log = a.log();
    assert!(log.contains("blokctl connection connect mail"), "{log}");
}

async fn two_replicas(tag: &str, db: &str, dir: &Path, provider: &Shared, cache_seconds: u64) {
    let url = provider.lock().unwrap().base.clone();
    let connections = json!({
        "store": "db", "cacheSeconds": cache_seconds, "accounts": { "mail": account(&url) }
    });
    declare(dir, &connections);
    let (ok, out) = run(&mut blokctl(dir, &["check"]));
    assert!(ok, "{out}");
    let a = Server::start(dir, db, "a").await;
    let b = Server::start(dir, db, "b").await;
    let replicas = [a, b];
    let [a, b] = &replicas;

    nobody_connected(a).await;
    a.connect().await;
    let (status, body) = b.get("/mail/count").await;
    assert_eq!(
        (status, &body["holds"]),
        (200, &json!(["accessToken"])),
        "{body}"
    );
    work_through_three_tokens(&replicas, provider).await;
    assert_eq!(a.state().await, "ok");
    let within = Duration::from_millis(if tag == "sqlite" { 1_500 } else { 1_000 });
    a_key_is_swapped_without_a_restart(&replicas, within).await;
    a_withdrawn_consent_shows(&replicas, provider).await;

    let unsigned = client().get(format!("{}/__blok/api/v1/connections", a.base));
    assert_eq!(unsigned.send().await.unwrap().status().as_u16(), 401);
    let audit = run(
        blokctl(dir, &["connection", "audit", "--verify", "--db", db])
            .env("BLOK_SECRETS_KEY", VAULT),
    );
    assert!(audit.0 && audit.1.contains("chain intact"), "{}", audit.1);
    for server in &replicas {
        let log = server.log();
        assert!(!log.contains("-xyz") && !log.contains("sk_new"), "{log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replicas_share_an_account_and_a_swapped_key_on_sqlite() {
    let provider = provider().await;
    let url = provider.lock().unwrap().base.clone();
    let dir = project("sqlite", &url);
    let file = dir.join("app.sqlite");
    let db = format!("sqlite://{}?mode=rwc", file.display());
    two_replicas("sqlite", &db, &dir, &provider, 1).await;
    // Nothing of a token is in the file, in any table: journal, runs and logs included.
    for part in ["app.sqlite", "app.sqlite-wal"] {
        let bytes = std::fs::read(dir.join(part)).unwrap_or_default();
        for secret in [
            "access-xyz",
            "refresh-xyz",
            "client-secret",
            "code-xyz",
            "sk_new",
        ] {
            let found = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "{secret} is readable in {part}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replicas_share_an_account_and_a_swapped_key_on_postgres() {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: set BLOK_TEST_POSTGRES_URL to a login that may CREATE DATABASE");
        return;
    };
    let name = format!("blok_accounts_{}", std::process::id());
    let scratch = ScratchDatabase::create(&server, &name).await.unwrap();
    let provider = provider().await;
    let url = provider.lock().unwrap().base.clone();
    let dir = project("postgres", &url);
    // An hour of cache: the other replica hears of a change by NOTIFY or not at all.
    two_replicas("postgres", scratch.url(), &dir, &provider, 3_600).await;
    scratch.drop_database().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits for the sign-in address `connection connect` prints.
fn printed_url(child: &mut Child) -> (String, BufReader<std::process::ChildStderr>) {
    let mut lines = BufReader::new(child.stderr.take().unwrap());
    let mut all = String::new();
    loop {
        let mut line = String::new();
        let read = lines.read_line(&mut line).unwrap();
        assert!(read > 0, "no address: {all}");
        if line.contains("/authorize?") {
            return (line.trim().to_owned(), lines);
        }
        all.push_str(&line);
    }
}

/// A catalog with one connector, `mail`, whose two Nodes need a scope each; its folder.
fn catalog(dir: &Path, url: &str) -> String {
    let catalog = dir.join("catalog");
    write(
        &catalog,
        "index.json",
        &json!({ "connectors": [{ "name": "mail", "version": "1.0.0", "path": "connectors/mail" }] })
            .to_string(),
    );
    let auth = json!({
        "type": "oauth2", "authorizeUrl": format!("{url}/authorize"), "tokenUrl": format!("{url}/token"),
        "pkce": true, "refresh": "rotates", "callbackHost": "127.0.0.1", "expiresIn": LIFE,
        "scopes": { "mail/count@1": ["mail.read"], "mail/send@1": ["mail.send"] },
    });
    let connector = json!({
        "name": "mail", "version": "1.0.0", "nodes": ["mail/count@1", "mail/send@1"],
        "connections": { "mail": { "provider": "mail", "fields": { "accessToken": "The token." } } },
        "auth": auth,
    });
    write(
        &catalog,
        "connectors/mail/connector.json",
        &connector.to_string(),
    );
    catalog.display().to_string()
}

/// One of the two mailboxes the person may read; the Node gets its id with the token.
fn choose_a_box(dir: &Path, url: &str) {
    let path = dir.join("catalog/connectors/mail/connector.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc["auth"]["fields"] = json!({ "accessToken": "access_token", "boxId": "chosen.id" });
    doc["auth"]["choose"] = json!({ "url": format!("{url}/boxes"), "label": "name" });
    std::fs::write(&path, doc.to_string()).unwrap();
}

fn add_client(dir: &Path) {
    let (ok, out) = run(&mut blokctl(
        dir,
        &[
            "connection",
            "add",
            "oauth-client",
            "--name",
            "mail-app",
            "--field",
            "clientId=app-1",
            "--field",
            "clientSecret=client-secret-xyz",
        ],
    ));
    assert!(ok, "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_terminal_connects_an_account_for_a_catalog_connector() {
    let provider = provider().await;
    let url = provider.lock().unwrap().base.clone();
    let dir = project("terminal", &url);
    let from = catalog(&dir, &url);
    let port = free_port().to_string();
    let args = [
        "connection",
        "connect",
        "mail",
        "--connector",
        "mail",
        "--from",
        &from,
        "--no-open",
        "--port",
        &port,
    ];
    let (ok, out) = run(&mut blokctl(&dir, &args));
    assert!(
        !ok && out.contains("connection add oauth-client --name mail-app"),
        "{out}"
    );
    add_client(&dir);
    choose_a_box(&dir, &url);

    let mut child = blokctl(&dir, &args)
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (address, mut rest) = printed_url(&mut child);
    let sent = query_of(&address);
    assert_eq!(sent["scope"], "mail.read", "only what the app uses");
    // The connector says its provider refuses `localhost`, as Spotify does (BLOK-474).
    assert!(sent["redirect_uri"].starts_with(&format!("http://127.0.0.1:{port}/")));
    pick(&sent["redirect_uri"], &sent["state"]).await;
    let out = child.wait_with_output().unwrap();
    let mut said = String::new();
    rest.read_to_string(&mut said).unwrap();
    assert!(out.status.success(), "{said}");

    let (ok, status) = run(&mut blokctl(&dir, &["connection", "status"]));
    assert!(
        ok && status.contains("mail ") && status.contains("ok"),
        "{status}"
    );
    assert!(!status.contains("-xyz"), "{status}");
    let count = ["run", "workflows/mail/count@1", "--input", "{}"];
    let (ok, out) = run(&mut blokctl(&dir, &count));
    assert!(
        ok && out.contains("\"unread\"") && out.contains("boxId"),
        "{out}"
    );
    let (ok, out) = run(&mut blokctl(&dir, &["connection", "disconnect", "mail"]));
    assert!(ok, "{out}");
    let (_, status) = run(&mut blokctl(&dir, &["connection", "status", "--json"]));
    assert!(status.contains("not_connected"), "{status}");
    let _ = std::fs::remove_dir_all(&dir);
}
