//! Studio's keys (BLOK-454) through the server's own router: what each key opens, route by route,
//! and when it stops. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, Response};
use blok_domain::{Principal, Workflow};
use blok_engine::studio_access::Permission::{self, Edit, Operate, See, SeeTables, SeeValues};
use blok_engine::studio_access::{
    ActSearch, StudioAccess, StudioAct, StudioKey, random_hex, secret_hash,
};
use blok_engine::table_look::TableLook;
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, KeepValues, RunJournal, SqlGateway, SqlStatement,
    TraceStore,
};
use blok_http::{Authenticator, HttpRequest};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::Caller;
use super::routes::RULES;
use crate::{BlokServerBuilder, ServerConfig};

const HOUR: u64 = 3_600_000;
const START: u64 = 1_800_000_000_000;

/// A clock the test moves.
#[derive(Debug, Clone)]
struct Hand(Arc<AtomicU64>);

impl Clock for Hand {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// `Bearer operator` holds the scope `blok:studio`; `Bearer customer` is an user of the app.
struct Tokens;

#[async_trait]
impl Authenticator for Tokens {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let scopes = match req.headers.get("authorization")?.first()? {
            "Bearer operator" => vec!["blok:studio".to_owned()],
            "Bearer customer" => vec![],
            _ => return None,
        };
        let caller = Caller {
            who: "usr_1".to_owned(),
            can: vec![],
            key: None,
            until_ms: None,
        };
        Some(Principal {
            scopes,
            ..super::principal_of(&caller)
        })
    }
}

struct App {
    router: Router,
    store: Arc<SqlStore>,
    engine: Arc<Engine>,
    clock: Hand,
    scratch: Option<ScratchDatabase>,
}

impl App {
    async fn new() -> Self {
        Self::on(Arc::new(SqlStore::in_memory_sqlite().await.unwrap()), None)
    }

    /// The same app on each database there is to test on.
    async fn each() -> Vec<Self> {
        let mut apps = vec![Self::new().await];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            let scratch =
                ScratchDatabase::create(&url, &format!("studio_{}", &random_hex().unwrap()[..12]))
                    .await
                    .unwrap();
            let store = SqlStore::connect(scratch.url()).await.unwrap();
            apps.push(Self::on(Arc::new(store), Some(scratch)));
        }
        apps
    }

    fn on(store: Arc<SqlStore>, scratch: Option<ScratchDatabase>) -> Self {
        let clock = Hand(Arc::new(AtomicU64::new(START)));
        let steps = json!([{ "name": "note", "node": "counter/incr@1",
            "inputs": { "key": "${request.body.card}" } }]);
        let result = json!({ "card": "${request.body.card}" });
        let wf = json!({ "name": "pay", "steps": steps, "result": result });
        let wf: Workflow = serde_json::from_value(wf).unwrap();
        let (engine, shapes) = EngineBuilder::new()
            .keep_values(KeepValues::All)
            .sql(Arc::clone(&store) as Arc<dyn SqlGateway>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
            .workflow("workflows/pay@1", wf.clone())
            .build()
            .unwrap();
        let engine = Arc::new(engine);
        let workflows = vec![("workflows/pay@1".to_owned(), wf)];
        let router = BlokServerBuilder::new(Arc::clone(&engine), workflows, shapes)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
            .studio_access(Arc::clone(&store) as Arc<dyn StudioAccess>)
            .tables(Arc::clone(&store) as Arc<dyn TableLook>)
            .clock(Arc::new(clock.clone()))
            .config(ServerConfig {
                studio_require_auth: true,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .authenticator(Arc::new(Tokens))
            .build()
            .unwrap()
            .into_router();
        Self {
            router,
            store,
            engine,
            clock,
            scratch,
        }
    }

    async fn key(&self, name: &str, can: &[Permission], ends: Option<u64>) -> (StudioKey, String) {
        let made = StudioKey::new(name, can, ends, None, START).unwrap();
        self.store
            .add_key(&made.0, &secret_hash(&made.1))
            .await
            .unwrap();
        made
    }

    async fn send(&self, req: axum::http::request::Builder, body: &str) -> Response<Body> {
        let req = req.body(Body::from(body.to_owned())).unwrap();
        self.router.clone().oneshot(req).await.unwrap()
    }

    async fn get(&self, path: &str, token: &str) -> (u16, Value) {
        let req = Request::get(path).header("authorization", format!("Bearer {token}"));
        read(self.send(req, "").await).await
    }

    async fn sign_in(&self, secret: &str, from: &str) -> Response<Body> {
        let req = Request::post("/__blok/api/v1/session").header("x-forwarded-for", from);
        self.send(req, &json!({ "key": secret }).to_string()).await
    }

    async fn with_cookie(&self, path: &str, cookie: &str) -> (u16, Value) {
        read(
            self.send(Request::get(path).header("cookie", cookie), "")
                .await,
        )
        .await
    }

    async fn done(self) {
        SqlStore::clone(&self.store).close().await;
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
    }

    fn passes(&self, ms: u64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }
}

async fn read(answer: Response<Body>) -> (u16, Value) {
    let status = answer.status().as_u16();
    let bytes = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn wrong_keys_of_one_visitor_lock_nobody_else_behind_the_same_network() {
    for app in App::each().await {
        let (_, good) = app.key("Ana", &[Permission::See], None).await;
        let edge = "198.51.100.7";
        let through = |who: &str| format!("{who}, {edge}");
        for _ in 0..10 {
            let answer = app
                .sign_in("blok_studio_wrong", &through("203.0.113.9"))
                .await;
            assert_eq!(answer.status(), 401);
        }
        let status = async |from: &str| app.sign_in(&good, from).await.status().as_u16();
        assert_eq!(status(&through("203.0.113.9")).await, 429);
        assert_eq!(status(&through("203.0.113.10")).await, 204);
        // A made-up visitor for each try does not go on for ever.
        for n in 0..190 {
            let made_up = through(&format!("10.1.0.{n}"));
            app.sign_in("blok_studio_wrong", &made_up).await;
        }
        assert_eq!(status(&through("203.0.113.10")).await, 429);
        assert_eq!(status("203.0.113.10, 198.51.100.8").await, 204);
        app.done().await;
    }
}

#[test]
fn who_reaches_us_with_no_proxy_is_its_own_address() {
    let mut req = Request::get("/").header("x-forwarded-for", "10.0.0.1, 10.0.0.2");
    let peer: std::net::SocketAddr = "203.0.113.5:4000".parse().unwrap();
    req.extensions_mut()
        .unwrap()
        .insert(axum::extract::ConnectInfo(peer));
    let from = super::came_from(&req.body(Body::empty()).unwrap());
    assert_eq!(from, [("203.0.113.5".to_owned(), 1)]);
}

/// What each route asks, written here a second time and by hand: a permission that changes in
/// `routes.rs` has to change here too. `-` answers to anybody, `all` to a key that manages keys.
const TABLE: &str = include_str!("table.txt");

fn table() -> Vec<(String, String, Vec<Permission>, bool)> {
    let lines = TABLE.lines().filter(|line| !line.trim().is_empty());
    let row = |line: &str| {
        let mut words = line.split_whitespace().map(str::to_owned);
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let needs: Vec<String> = words.collect();
        let manages = needs == ["all"];
        let needs = if manages {
            Permission::KEEPER.to_vec()
        } else if needs == ["-"] {
            vec![]
        } else {
            let parse = |text: &String| Permission::parse(text).unwrap();
            needs.iter().map(parse).collect()
        };
        (method, path, needs, manages)
    };
    lines.map(row).collect()
}

/// `path` with its parameters filled in.
fn real(path: &str) -> String {
    let part = |part: &str| {
        if part.starts_with([':', '*']) {
            "x"
        } else {
            part
        }
        .to_owned()
    };
    path.split('/').map(part).collect::<Vec<_>>().join("/")
}

#[tokio::test]
async fn each_route_opens_to_its_permission_and_to_nothing_less() {
    let table = table();
    let routes = |r: Vec<(String, String)>| r.into_iter().collect::<BTreeSet<_>>();
    let named = routes(table.iter().map(|t| (t.0.clone(), t.1.clone())).collect());
    let rules = RULES
        .iter()
        .map(|r| (r.method.to_owned(), r.path.to_owned()));
    assert_eq!(
        named,
        routes(rules.collect()),
        "table.txt names other routes"
    );

    let app = App::new().await;
    let mut callers = vec![("customer".to_owned(), None), ("operator".to_owned(), None)];
    for mask in 0..16_u8 {
        let mut can = vec![See];
        let rest = [SeeValues, Operate, Edit, SeeTables]
            .into_iter()
            .enumerate();
        can.extend(
            rest.filter(|(bit, _)| mask & (1 << bit) != 0)
                .map(|(_, p)| p),
        );
        let (_, secret) = app.key(&format!("key {mask}"), &can, None).await;
        callers.push((secret, Some(can)));
    }
    let mut asked = 0;
    for (method, path, needs, manages) in &table {
        for (token, can) in &callers {
            let req = Request::builder().method(method.as_str()).uri(real(path));
            let req = req.header("authorization", format!("Bearer {token}"));
            let answer = app.send(req, "").await;
            let status = answer.status().as_u16();
            let streams = answer
                .headers()
                .get("content-type")
                .is_some_and(|kind| kind == "text/event-stream");
            // A stream does not end, and it was let in.
            let body = if streams {
                Value::Null
            } else {
                read(answer).await.1
            };
            let refused = status == 403 && body["error"] == "forbidden";
            let opens = if let Some(can) = can {
                needs.iter().all(|p| can.contains(p))
            } else {
                // As before there were keys: a token with the scope reaches everything but them,
                // and but the tables.
                let none = *manages || needs.contains(&SeeTables);
                needs.is_empty() || (token == "operator" && !none)
            };
            assert_eq!(
                !refused, opens,
                "{method} {path} {token} {can:?}: {status} {body}"
            );
            assert_ne!(status, 401, "{method} {path} {token}: {body}");
            asked += 1;
        }
        let req = Request::builder().method(method.as_str()).uri(real(path));
        let status = app.send(req, "").await.status().as_u16();
        assert_eq!(
            status != 401,
            needs.is_empty(),
            "{method} {path} with no key: {status}"
        );
    }
    assert_eq!(asked, table.len() * 18);
}

#[tokio::test]
async fn a_key_becomes_a_session_that_ends_with_it() {
    for app in App::each().await {
        let (key, secret) = app.key("Ana", &[Operate], Some(START + 2 * HOUR)).await;
        let answer = app.sign_in(&secret, "203.0.113.1").await;
        assert_eq!(answer.status(), 204);
        let cookie = answer.headers()["set-cookie"].to_str().unwrap().to_owned();
        for part in [
            "Path=/__blok;",
            "Max-Age=7200;",
            "HttpOnly",
            "SameSite=Strict",
            "Secure",
        ] {
            assert!(cookie.contains(part), "{part} in {cookie}");
        }
        let session = cookie.split(';').next().unwrap().to_owned();
        assert!(!cookie.contains(&secret));

        let (status, about) = app.with_cookie("/__blok/api/v1", &session).await;
        assert_eq!(status, 200);
        assert_eq!(about["signedIn"], true);
        assert_eq!(about["who"]["name"], "Ana");
        let can = &about["can"];
        assert_eq!((&can["see"], &can["operate"]), (&json!(true), &json!(true)));
        for no in ["seeValues", "edit", "test", "try", "keys"] {
            assert_eq!(can[no], false, "{no}");
        }
        let (status, _) = app.with_cookie("/__blok/api/v1/runs", &session).await;
        assert_eq!(status, 200);

        // Cancelled: the next request is refused, with the key and with the session.
        assert!(app.store.cancel_key(&key.id, None, START).await.unwrap());
        assert_eq!(
            app.with_cookie("/__blok/api/v1/runs", &session).await.0,
            401
        );
        assert_eq!(app.get("/__blok/api/v1/runs", &secret).await.0, 401);
        assert_eq!(app.sign_in(&secret, "203.0.113.1").await.status(), 401);
        let (status, about) = app.with_cookie("/__blok/api/v1", &session).await;
        assert_eq!(status, 200);
        assert_eq!(
            about,
            json!({ "api": 1, "signIn": true, "signedIn": false })
        );

        // Expired, and signed out.
        let (_, secret) = app.key("Bia", &[See], Some(START + 2 * HOUR)).await;
        let sign_in = || async {
            let answer = app.sign_in(&secret, "203.0.113.2").await;
            let cookie = answer.headers()["set-cookie"].to_str().unwrap().to_owned();
            cookie.split(';').next().unwrap().to_owned()
        };
        let (out, stays) = (sign_in().await, sign_in().await);
        let req = Request::delete("/__blok/api/v1/session").header("cookie", &out);
        assert_eq!(app.send(req, "").await.status(), 204);
        assert_eq!(app.with_cookie("/__blok/api/v1/runs", &out).await.0, 401);
        assert_eq!(app.with_cookie("/__blok/api/v1/runs", &stays).await.0, 200);
        app.passes(2 * HOUR);
        assert_eq!(app.with_cookie("/__blok/api/v1/runs", &stays).await.0, 401);
        assert_eq!(app.get("/__blok/api/v1/runs", &secret).await.0, 401);
        app.done().await;
    }
}

#[tokio::test]
async fn wrong_keys_stop_being_answered_and_another_address_is_not_locked_out() {
    for app in App::each().await {
        let (_, good) = app.key("Ana", &[See], None).await;
        for _ in 0..10 {
            assert_eq!(
                app.sign_in("blok_studio_wrong", "203.0.113.9")
                    .await
                    .status(),
                401
            );
        }
        // Not even the right one, or a guess would be told from a wrong one by waiting.
        let answer = app.sign_in(&good, "203.0.113.9").await;
        assert_eq!(answer.status(), 429);
        let wait: u64 = answer.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=900).contains(&wait), "{wait}");
        assert_eq!(app.sign_in(&good, "203.0.113.10").await.status(), 204);
        app.passes(wait * 1000);
        assert_eq!(app.sign_in(&good, "203.0.113.9").await.status(), 204);
        app.done().await;
    }
}

#[tokio::test]
async fn who_may_not_see_the_data_never_gets_it() {
    for app in App::each().await {
        let options = CallOptions {
            run_id: Some("run_card".to_owned()),
            ..CallOptions::default()
        };
        let request = json!({ "body": { "card": "4242-card" }, "headers": {} });
        let run = app
            .engine
            .call_with_options("workflows/pay@1", request, options);
        run.await.unwrap();
        let (_, sees) = app.key("Ana", &[See], None).await;
        let (_, sees_all) = app.key("Bia", &[SeeValues], None).await;
        let path = "/__blok/api/v1/runs/run_card";
        let (status, whole) = app.get(path, &sees_all).await;
        assert_eq!(status, 200);
        assert!(whole.to_string().contains("4242-card"), "{whole}");
        let (status, hidden) = app.get(path, &sees).await;
        assert_eq!(status, 200);
        assert!(!hidden.to_string().contains("4242-card"), "{hidden}");
        assert!(hidden.to_string().contains(r#""hidden":true"#), "{hidden}");

        for (token, shows) in [(&sees, false), (&sees_all, true)] {
            let req = Request::get("/__blok/api/v1/live?run=run_card");
            let req = req.header("authorization", format!("Bearer {token}"));
            let answer = app.send(req, "").await;
            // The run ended, so its stream ends too.
            let all = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
            let all = String::from_utf8(all.to_vec()).unwrap();
            assert!(all.contains("run_card"), "{all}");
            assert_eq!(all.contains("4242-card"), shows, "{all}");
        }
        app.done().await;
    }
}

fn acts(record: &Value) -> Vec<String> {
    let row = |act: &Value| {
        let text = |field: &str| act[field].as_str().unwrap().to_owned();
        format!("{}: {} {}", text("who"), text("action"), act["status"])
    };
    record["acts"].as_array().unwrap().iter().map(row).collect()
}

#[tokio::test]
async fn each_action_is_recorded_with_who_did_it() {
    for app in App::each().await {
        let (_, secret) = app.key("Ana", &Permission::ALL, Some(START + HOUR)).await;
        let bearer = format!("Bearer {secret}");
        let body = json!({ "name": "Bia", "can": ["operate"], "expires": "never" });
        let req = Request::post("/__blok/api/v1/keys").header("authorization", &bearer);
        let (status, made) = read(app.send(req, &body.to_string()).await).await;
        assert_eq!(status, 201, "{made}");
        let (key, theirs) = (&made["key"], made["secret"].as_str().unwrap());
        assert_eq!(key["can"], json!(["see", "operate"]));
        assert_eq!(key["createdBy"], "Ana");
        // No key outlives the one that made it.
        assert_eq!(key["expiresAtMs"], START + HOUR);

        app.passes(1000);
        let req = Request::post("/__blok/api/v1/queues/mail/retry");
        let req = req.header("authorization", format!("Bearer {theirs}"));
        let done = app.send(req, "{}").await.status().as_u16();
        app.passes(1000);
        let gone = format!("/__blok/api/v1/keys/{}", key["id"].as_str().unwrap());
        let req = Request::delete(&gone).header("authorization", &bearer);
        assert_eq!(app.send(req, "").await.status(), 200);

        // Who did not get in did nothing.
        let (status, refused) = app.get("/__blok/api/v1/keys", theirs).await;
        assert_eq!(status, 401, "{refused}");
        let (status, record) = app.get("/__blok/api/v1/audit", &secret).await;
        assert_eq!(status, 200);
        let expected = [
            "Ana: DELETE /__blok/api/v1/keys/:id 200".to_owned(),
            format!("Bia: POST /__blok/api/v1/queues/:queue/retry {done}"),
            "Ana: POST /__blok/api/v1/keys 201".to_owned(),
        ];
        assert_eq!(acts(&record), expected);
        assert_eq!(record["acts"][0]["target"], gone);
        assert!(!record.to_string().contains("blok_studio_"), "{record}");

        let (_, listed) = app.get("/__blok/api/v1/keys", &secret).await;
        let listed = listed["keys"].as_array().unwrap();
        let mut both: Vec<_> = listed
            .iter()
            .map(|key| {
                (
                    key["name"].as_str().unwrap(),
                    key["state"].as_str().unwrap(),
                )
            })
            .collect();
        both.sort_unstable();
        assert_eq!(both, [("Ana", "active"), ("Bia", "cancelled")]);
        app.done().await;
    }
}

#[tokio::test]
async fn the_record_is_read_by_pages_and_by_key_and_says_what_nobody_knows_the_end_of() {
    for app in App::each().await {
        let (ana, secret) = app.key("Ana", &Permission::ALL, None).await;
        // Two of one moment, and one whose process died before the answer.
        for (id, at_ms, status) in [("a", 1, Some(200)), ("b", 1, Some(200)), ("c", 2, None)] {
            let act = StudioAct {
                id: id.to_owned(),
                at_ms: START + at_ms,
                who: "Ana".to_owned(),
                key_id: (id != "b").then(|| ana.id.clone()),
                action: id.to_owned(),
                target: "/".to_owned(),
                status,
            };
            app.store.begin_act(&act).await.unwrap();
        }
        let audit = |query: String| {
            let (app, secret) = (&app, &secret);
            async move {
                let path = format!("/__blok/api/v1/audit?{query}");
                app.get(&path, secret).await
            }
        };
        let (_, first) = audit("limit=2".to_owned()).await;
        assert_eq!(acts(&first), ["Ana: c null", "Ana: b 200"]);
        let next = first["next"].as_str().unwrap();
        let (_, last) = audit(format!("limit=2&before={next}")).await;
        assert_eq!(acts(&last), ["Ana: a 200"]);
        assert_eq!(last["next"], Value::Null);
        let (_, own) = audit(format!("key={}", ana.id)).await;
        assert_eq!(acts(&own), ["Ana: c null", "Ana: a 200"]);
        for wrong in ["before=yesterday", "who=Ana"] {
            assert_eq!(audit(wrong.to_owned()).await.0, 400, "{wrong}");
        }
        app.done().await;
    }
}

/// The record is written before the action: with nowhere to write it, nothing is done.
#[tokio::test]
async fn an_action_that_cannot_be_recorded_is_not_done() {
    let app = App::new().await;
    let (_, secret) = app.key("Ana", &Permission::ALL, None).await;
    let gateway: &dyn SqlGateway = app.store.as_ref();
    let drop = blok_engine::SqlStatement {
        sql: "DROP TABLE blok_studio_acts".to_owned(),
        params: vec![],
        expect: None,
    };
    gateway.run(&[drop]).await.unwrap();
    let req =
        Request::post("/__blok/api/v1/keys").header("authorization", format!("Bearer {secret}"));
    let body = json!({ "name": "Bia", "can": ["see"] }).to_string();
    let (status, answer) = read(app.send(req, &body).await).await;
    assert_eq!(
        (status, &answer["error"]),
        (503, &json!("access_unavailable"))
    );
    assert_eq!(app.store.keys().await.unwrap().len(), 1);
    assert!(
        app.store
            .acts(&ActSearch {
                limit: 1,
                ..ActSearch::default()
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_search_offers_what_the_key_opens_and_no_data() {
    let app = App::new().await;
    let options = CallOptions {
        run_id: Some("run_card".to_owned()),
        ..CallOptions::default()
    };
    let request = json!({ "body": { "card": "4242-card" }, "headers": {} });
    let run = app
        .engine
        .call_with_options("workflows/pay@1", request, options);
    run.await.unwrap();
    let offers = |found: &Value| {
        let hits = found["actions"]["hits"].as_array().unwrap().iter();
        hits.map(|hit| hit["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let (_, sees) = app.key("Ana", &[See], None).await;
    let (_, operates) = app.key("Bia", &[See, Operate], None).await;
    let (status, found) = app.get("/__blok/api/v1/search?q=run_card", &sees).await;
    assert_eq!(status, 200);
    assert_eq!(found["runs"]["total"], 1, "{found}");
    assert!(!found.to_string().contains("4242-card"), "{found}");
    let (_, found) = app.get("/__blok/api/v1/search", &sees).await;
    assert!(offers(&found).is_empty(), "{found}");
    let (_, found) = app.get("/__blok/api/v1/search", &operates).await;
    let offered = offers(&found);
    assert!(offered.contains(&"runs.failed".to_owned()), "{found}");
    assert!(!offered.contains(&"workflow.new".to_owned()), "{found}");
    app.done().await;
}

async fn shop(app: &App) {
    let gateway: &dyn SqlGateway = app.store.as_ref();
    for sql in [
        "CREATE TABLE clients (id bigint PRIMARY KEY, name text, password_hash text, prefs text)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, client bigint REFERENCES clients(id), state text)",
        "INSERT INTO clients VALUES (7, 'Ana', 'hash-of-ana', '{\"token\":\"tk_ana\",\"lang\":\"pt\"}')",
        "INSERT INTO orders VALUES (1, 7, 'paid'), (2, 7, 'open'), (3, NULL, 'paid')",
    ] {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params: vec![],
            expect: None,
        };
        gateway.run(&[statement]).await.unwrap();
    }
}

async fn ask(app: &App, path: &str, token: &str, body: Value) -> (u16, Value) {
    let path = format!("/__blok/api/v1/tables/{path}");
    let req = Request::post(path).header("authorization", format!("Bearer {token}"));
    read(app.send(req, &body.to_string()).await).await
}

#[tokio::test]
async fn rows_open_to_their_own_permission_and_each_reading_is_recorded() {
    for app in App::each().await {
        shop(&app).await;
        let (_, keeper) = app.key("Bruno", &Permission::KEEPER, None).await;
        let (_, looker) = app.key("Ana", &[SeeTables], None).await;

        // Which tables there are, to whoever sees the app: none of BLOK's own.
        let (_, body) = app.get("/__blok/api/v1/tables", &keeper).await;
        let names = body["tables"].as_array().unwrap().iter();
        let names: Vec<&str> = names.map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["clients", "orders"]);
        assert_eq!(
            body["tables"][1]["rows"],
            json!({ "count": 3, "sure": "exact" })
        );
        let one = "/__blok/api/v1/tables/blok_studio_keys";
        assert_eq!(app.get(one, &looker).await.0, 404);
        assert_eq!(
            ask(&app, "blok_studio_keys/rows", &looker, json!({}))
                .await
                .0,
            404
        );

        // A key with every other permission does not open the rows, nor makes one that does.
        let (status, body) = ask(&app, "orders/rows", &keeper, json!({})).await;
        assert_eq!((status, &body["error"]), (403, &json!("forbidden")));
        let make = Request::post("/__blok/api/v1/keys");
        let make = make.header("authorization", format!("Bearer {keeper}"));
        let asked = json!({ "name": "me", "can": ["seeTables"] }).to_string();
        assert_eq!(app.send(make, &asked).await.status(), 403);

        let paid = json!({ "filters": [{ "column": "state", "op": "is", "value": "paid" }] });
        let (status, body) = ask(&app, "orders/rows", &looker, paid).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["columns"], json!(["id", "client", "state"]));
        assert_eq!(body["rows"][0]["cells"], json!(["3", null, "paid"]));
        assert_eq!(body["rows"][1]["names"], json!({ "client": "Ana" }));
        assert_eq!(body["total"], json!({ "count": 2, "sure": "exact" }));

        let acts = app
            .store
            .acts(&ActSearch {
                limit: 9,
                ..ActSearch::default()
            })
            .await;
        // Two acts of the same millisecond have no order.
        let read = "POST /__blok/api/v1/tables/:table/rows";
        let acts = acts.unwrap().into_iter();
        let acts: Vec<_> = acts
            .filter(|a| a.action == read && a.who == "Ana")
            .collect();
        let [act] = acts.as_slice() else {
            panic!("one reading, one line: {acts:?}");
        };
        assert_eq!(act.target, "/__blok/api/v1/tables/orders/rows?by=state");
        assert_eq!(act.status, Some(200));
        app.done().await;
    }
}

#[tokio::test]
async fn no_key_sees_a_secret_or_finds_a_row_by_one() {
    for app in App::each().await {
        shop(&app).await;
        let (_, all) = app.key("Ana", &Permission::ALL, None).await;
        let (_, body) = app.get("/__blok/api/v1/tables/clients", &all).await;
        assert_eq!(body["columns"][2]["name"], "password_hash");
        assert_eq!(body["columns"][2]["hidden"], true);

        let open = json!({ "key": { "id": "7" } });
        let (status, body) = ask(&app, "clients/row", &all, open).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["columns"], json!(["id", "name", "prefs"]));
        let text = body.to_string();
        assert!(
            !text.contains("hash-of-ana") && !text.contains("tk_ana"),
            "{text}"
        );
        assert!(text.contains("lang"), "{text}");
        let links = json!([{ "table": "orders", "column": "client", "value": "7", "count": 2, "more": false }]);
        assert_eq!(body["links"], links);

        for asked in [
            json!({ "filters": [{ "column": "password_hash", "op": "contains", "value": "a" }] }),
            json!({ "filters": [{ "column": "password_hash", "op": "filled" }] }),
            json!({ "order": { "column": "password_hash" } }),
            json!({ "order": { "column": "id\" DESC; --" } }),
        ] {
            let (status, body) = ask(&app, "clients/rows", &all, asked.clone()).await;
            assert_eq!(
                (status, &body["error"]),
                (400, &json!("invalid_request")),
                "{asked}"
            );
        }
        let inside =
            json!({ "filters": [{ "column": "prefs", "op": "contains", "value": "tk_a" }] });
        let (_, body) = ask(&app, "clients/rows", &all, inside).await;
        assert_eq!(body["rows"], json!([]));
        let word = json!({ "filters": [{ "column": "id", "op": "is", "value": "seven" }] });
        let (status, body) = ask(&app, "clients/rows", &all, word).await;
        assert_eq!((status, &body["error"]), (400, &json!("table_bad_value")));
        app.done().await;
    }
}
