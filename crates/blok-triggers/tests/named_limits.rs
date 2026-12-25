//! blok.json `rateLimits` (BLOK-342, ADR 0070) over HTTP: routes that spend one allowance, whose
//! allowance it is, what every answer says of it, and one count for all replicas. The shared ones
//! run on SQLite, and on Postgres with `BLOK_TEST_POSTGRES_URL`.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request};
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{Clock, EngineBuilder, FixedClock, NodeContext, NodeHandler, SqlGateway};
use blok_http::{NamedLimits, http_binding};
use blok_store_sql::SqlStore;
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const START: u64 = 1_767_225_601_000;

/// `keys/verify@1`: `env1_a` and `env1_b` are two keys of `env1`; `pub_x` is a public token,
/// `own_x` a caller who says nothing of its limit, `lost_x` one whose limit does not exist.
struct Keys(NodeContract);

#[async_trait]
impl NodeHandler for Keys {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let key = input["credential"].as_str().unwrap_or_default();
        Ok(match key.split_once('_') {
            Some(("env1", _)) => json!({ "subject": key, "rateLimit": { "key": "env1" } }),
            Some(("pub", _)) => {
                json!({ "subject": "env1", "rateLimit": { "key": key, "name": "public" } })
            }
            Some(("lost", _)) => json!({ "subject": key, "rateLimit": { "name": "nowhere" } }),
            Some(("own", _)) => json!({ "subject": key, "roles": ["reader"] }),
            Some(("down", _)) => return Err(BlokError::unexpected("gone", "keys/verify@1")),
            _ => {
                return Err(BlokError::business(
                    "unknown_key",
                    "No such key.",
                    "keys/verify@1",
                ));
            }
        })
    }
}

fn keys() -> Arc<Keys> {
    let text = json!({ "type": "string" });
    let raw = json!({
        "id": "keys/verify@1",
        "input": { "type": "object", "required": ["credential"], "properties": { "credential": text } },
        "output": { "type": "object", "additionalProperties": false, "required": ["subject"],
            "properties": { "subject": text, "roles": { "type": "array", "items": text },
                "rateLimit": { "type": "object", "additionalProperties": false,
                    "properties": { "key": text, "name": text } } } },
        "errors": ["unknown_key"],
        "effects": ["db.read"]
    });
    Arc::new(Keys(serde_json::from_value(raw).unwrap()))
}

fn limits(shared: bool) -> Value {
    json!({
        "api": { "paths": ["/api/*"], "except": ["/api/time"], "limit": 4, "refill": 2,
            "per": "10s", "headers": "x-ratelimit", "shared": shared },
        "public": { "limit": 2, "per": "1m", "headers": "x-ratelimit", "shared": shared },
        "quiet": { "paths": ["/api/quiet"], "limit": 1, "per": "1h", "shared": shared }
    })
}

struct App {
    http: Router,
    clock: Arc<FixedClock>,
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }

    /// The status and what is left.
    fn left(&self) -> (u16, Option<&str>) {
        (self.status, self.header("x-ratelimit-remaining"))
    }
}

impl App {
    async fn get(&self, path: &str, key: Option<&str>) -> Answer {
        let mut req = Request::get(path).header("x-forwarded-for", "198.51.100.7");
        if let Some(key) = key {
            req = req.header("authorization", format!("Bearer {key}"));
        }
        let res = self.http.clone().oneshot(req.body(Body::empty()).unwrap());
        let (parts, body) = res.await.unwrap().into_parts();
        let bytes = to_bytes(body, usize::MAX).await.unwrap();
        Answer {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }
}

fn route(path: &str, trigger: &Value) -> Workflow {
    let mut http = trigger.clone();
    http["method"] = json!("GET");
    http["path"] = json!(path);
    http["errorBody"] = json!({
        "body": { "error": "${message}" },
        "codes": {
            "unauthenticated": { "body": { "title": "Unauthorized" }, "contentType": "application/problem+json" },
            "unknown_key": { "body": { "error": "${message}" }, "contentType": "application/json" },
            "rate_limited": {
                "body": { "detail": "${remaining}/${limit}, in ${retryAfter} s", "reset": "${reset}" },
                "contentType": "application/problem+json"
            }
        }
    });
    serde_json::from_value(json!({
        "name": path, "description": "A route.", "trigger": { "http": http },
        "steps": [{ "name": "said", "node": "data/map@1", "inputs": { "ok": true } }], "result": { "ok": true }
    }))
    .unwrap()
}

/// One replica; with a `store`, its limits are counted there.
fn app(store: Option<&Arc<SqlStore>>) -> App {
    app_with(store, limits(store.is_some()))
}

fn app_with(store: Option<&Arc<SqlStore>>, limits: Value) -> App {
    let required = json!({ "auth": { "mode": "required", "verify": "keys/verify@1" } });
    let mut admin = required.clone();
    admin["auth"]["roles"] = json!(["admin"]);
    let routes = [
        ("/api/runs", required.clone()),
        ("/api/tasks/:id", required.clone()),
        ("/api/time", required.clone()),
        ("/api/quiet", required.clone()),
        ("/api/admin", admin),
        ("/api/open", json!({})),
        (
            "/api/tight",
            json!({ "rateLimit": { "limit": 1, "per": "1h" } }),
        ),
        ("/other", required),
    ];
    let clock = Arc::new(FixedClock::new(START));
    let mut builder = EngineBuilder::new()
        .node(keys())
        .clock(Arc::clone(&clock) as Arc<dyn Clock>);
    if let Some(store) = store {
        builder = builder.sql(Arc::clone(store) as Arc<dyn SqlGateway>);
    }
    let mut bindings = Vec::new();
    for (path, trigger) in routes {
        let (id, wf) = (format!("workflows{path}@1"), route(path, &trigger));
        bindings.push(http_binding(&id, &wf, &BTreeMap::new()).unwrap().unwrap());
        builder = builder.workflow(&id, wf);
    }
    let engine = Arc::new(builder.build().unwrap().0);
    let named = serde_json::from_value(limits).unwrap();
    let config = AxumHttpConfig {
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        limits: Some(Arc::new(NamedLimits::new(named, Vec::new()).unwrap())),
        ..AxumHttpConfig::default()
    };
    App {
        http: build_http_router(bindings, &engine, &config),
        clock,
    }
}

#[tokio::test]
async fn routes_of_a_group_spend_one_allowance_per_key() {
    let app = app(None);
    let first = app.get("/api/runs?page=2", Some("env1_a")).await;
    assert_eq!(first.left(), (200, Some("3")));
    assert_eq!(first.header("x-ratelimit-limit"), Some("4"));
    let reset = (START + 10_000).to_string();
    assert_eq!(first.header("x-ratelimit-reset"), Some(reset.as_str()));
    // Another route, and another key of the same environment.
    assert_eq!(
        app.get("/api/tasks/t1", Some("env1_b")).await.left(),
        (200, Some("2"))
    );
    // Another caller has its own.
    assert_eq!(
        app.get("/api/runs", Some("own_c")).await.left(),
        (200, Some("3"))
    );
    assert_eq!(
        app.get("/api/runs", Some("env1_a")).await.left(),
        (200, Some("1"))
    );
    assert_eq!(
        app.get("/api/runs", Some("env1_a")).await.left(),
        (200, Some("0"))
    );

    app.clock.advance_ms(3_500);
    let refused = app.get("/api/tasks/t2", Some("env1_b")).await;
    assert_eq!(refused.left(), (429, Some("0")));
    assert_eq!(refused.header("retry-after"), Some("7"));
    assert_eq!(
        refused.header("content-type"),
        Some("application/problem+json")
    );
    let body = json!({ "detail": "0/4, in 7 s", "reset": START + 10_000 });
    assert_eq!(refused.body, body);

    // Two come back at the reset, all together.
    app.clock.set_ms(START + 10_000);
    assert_eq!(
        app.get("/api/runs", Some("env1_a")).await.left(),
        (200, Some("1"))
    );
}

#[tokio::test]
async fn routes_outside_the_group_say_nothing() {
    let app = app(None);
    for path in ["/api/time", "/other", "/api/quiet"] {
        assert_eq!(
            app.get(path, Some("env1_a")).await.left(),
            (200, None),
            "{path}"
        );
    }
    // The closer limit counted there, without headers.
    assert_eq!(
        app.get("/api/quiet", Some("env1_b")).await.left(),
        (429, None)
    );
    // A route's own `rateLimit` is the only one it keeps.
    assert_eq!(app.get("/api/tight", None).await.left(), (200, None));
    assert_eq!(app.get("/api/tight", None).await.left(), (429, None));
    assert_eq!(
        app.get("/api/runs", Some("env1_a")).await.left(),
        (200, Some("3"))
    );
}

#[tokio::test]
async fn a_verify_node_picks_another_limit() {
    let app = app(None);
    app.clock.set_ms(START + 58_500);
    let token = Some("pub_1");
    let first = app.get("/api/runs", token).await;
    assert_eq!(first.left(), (200, Some("1")));
    assert_eq!(first.header("x-ratelimit-limit"), Some("2"));
    assert_eq!(app.get("/api/runs", token).await.left(), (200, Some("0")));
    let refused = app.get("/api/runs", token).await;
    // The window is the clock's minute, whenever the first request came.
    let minute = START / 60_000 * 60_000 + 60_000;
    assert_eq!(refused.left(), (429, Some("0")));
    assert_eq!(refused.body["reset"], json!(minute));
    assert_eq!(
        app.get("/api/runs", Some("pub_2")).await.left(),
        (200, Some("1"))
    );
    app.clock.set_ms(minute);
    assert_eq!(app.get("/api/runs", token).await.left(), (200, Some("1")));
    // One that does not exist leaves the path's own.
    assert_eq!(
        app.get("/api/runs", Some("lost_1")).await.left(),
        (200, Some("3"))
    );
}

#[tokio::test]
async fn refusals_count_too_when_they_say_who() {
    let app = app(None);
    // A wrong key by itself, each with its own allowance, until even its 401 is a 429.
    for left in ["3", "2", "1", "0"] {
        let refused = app.get("/api/runs", Some("wrong")).await;
        assert_eq!(refused.left(), (401, Some(left)));
        assert_eq!(refused.header("content-type"), Some("application/json"));
        assert_eq!(refused.body, json!({ "error": "No such key." }));
    }
    assert_eq!(app.get("/api/runs", Some("wrong")).await.status, 429);
    assert_eq!(
        app.get("/api/runs", Some("wrong2")).await.left(),
        (401, Some("3"))
    );
    // Someone who may not: their own allowance.
    assert_eq!(
        app.get("/api/admin", Some("own_c")).await.left(),
        (403, Some("3"))
    );
    assert_eq!(
        app.get("/api/runs", Some("own_c")).await.left(),
        (200, Some("2"))
    );
    // Nobody: refused before any count, however often.
    for _ in 0..6 {
        let nobody = app.get("/api/runs", None).await;
        assert_eq!(nobody.left(), (401, None));
        assert_eq!(
            nobody.header("content-type"),
            Some("application/problem+json")
        );
        assert_eq!(nobody.body, json!({ "title": "Unauthorized" }));
    }
    // A check that could not be made is nobody's either.
    assert_eq!(
        app.get("/api/runs", Some("down_1")).await.left(),
        (503, None)
    );
    // An open route counts by address.
    assert_eq!(app.get("/api/open", None).await.left(), (200, Some("3")));
    assert_eq!(app.get("/api/open", None).await.left(), (200, Some("2")));
}

/// Two replicas, each as if it were alone, on one store.
async fn one_count_for_two_replicas(store: SqlStore) {
    let store = Arc::new(store);
    let (a, b) = (app(Some(&store)), app(Some(&store)));
    // A key of this run's own: the Postgres database is kept between runs.
    let tag = std::process::id();
    let key = format!("own_{tag}-{START}");
    let mut left = Vec::new();
    for replica in [&a, &b, &a, &b] {
        let ans = replica.get("/api/runs", Some(&key)).await;
        let reset = (START + 10_000).to_string();
        assert_eq!(ans.header("x-ratelimit-reset"), Some(reset.as_str()));
        left.push((ans.status, ans.left().1.unwrap().to_owned()));
    }
    let want = ["3", "2", "1", "0"].map(|n| (200, n.to_owned()));
    assert_eq!(left, want);
    for replica in [&a, &b] {
        replica.clock.advance_ms(9_000);
        let refused = replica.get("/api/runs", Some(&key)).await;
        assert_eq!(refused.left(), (429, Some("0")));
        assert_eq!(refused.header("retry-after"), Some("1"));
        replica.clock.advance_ms(1_000);
    }
    assert_eq!(
        a.get("/api/runs", Some(&key)).await.left(),
        (200, Some("1"))
    );
    assert_eq!(
        b.get("/api/runs", Some(&key)).await.left(),
        (200, Some("0"))
    );
    assert_eq!(a.get("/api/runs", Some(&key)).await.status, 429);
    one_window_for_two_replicas(&a, &b).await;
}

/// A public token's window, spent over both.
async fn one_window_for_two_replicas(a: &App, b: &App) {
    let token = format!("pub_{}", std::process::id());
    assert_eq!(
        a.get("/api/runs", Some(&token)).await.left(),
        (200, Some("1"))
    );
    assert_eq!(
        b.get("/api/runs", Some(&token)).await.left(),
        (200, Some("0"))
    );
    let refused = a.get("/api/runs", Some(&token)).await;
    assert_eq!(
        refused.body["reset"],
        json!(START / 60_000 * 60_000 + 60_000)
    );
}

/// `limit` 300, asked 500 times at once over two replicas: 300 pass, each told another number left.
async fn a_crowd_gets_exactly_the_limit(store: SqlStore) {
    let store = Arc::new(store);
    let mut crowd = limits(true);
    crowd["api"]["limit"] = json!(300);
    let (a, b) = (
        Arc::new(app_with(Some(&store), crowd.clone())),
        Arc::new(app_with(Some(&store), crowd)),
    );
    let key = format!("own_crowd-{}", std::process::id());
    let asked: Vec<_> = (0..500)
        .map(|i| {
            let (app, key) = (Arc::clone(if i % 2 == 0 { &a } else { &b }), key.clone());
            tokio::spawn(async move {
                let ans = app.get("/api/runs", Some(&key)).await;
                (ans.status, ans.left().1.unwrap().parse::<u32>().unwrap())
            })
        })
        .collect();
    let mut passed = Vec::new();
    for one in asked {
        match one.await.unwrap() {
            (200, left) => passed.push(left),
            refused => assert_eq!(refused, (429, 0)),
        }
    }
    passed.sort_unstable();
    assert_eq!(passed, (0..300).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_passes_exactly_the_limit_on_sqlite() {
    a_crowd_gets_exactly_the_limit(SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_passes_exactly_the_limit_on_postgres() {
    let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    a_crowd_gets_exactly_the_limit(SqlStore::connect(&url).await.unwrap()).await;
}

#[tokio::test]
async fn a_shared_limit_is_one_count_on_sqlite() {
    one_count_for_two_replicas(SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test]
async fn a_shared_limit_is_one_count_on_postgres() {
    let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    let store = SqlStore::connect(&url).await.unwrap();
    let sql = "DELETE FROM blok_limits WHERE limit_key LIKE 'rateLimits:%'";
    let clean = blok_engine::SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    store.run(&[clean]).await.unwrap();
    one_count_for_two_replicas(store).await;
}
