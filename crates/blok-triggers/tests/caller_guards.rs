//! Who is calling, before the run: an app's own API key becomes the principal through
//! `auth.verify` (CORE-48, CORE-49), on http routes and MCP tools, and `rateLimit.shared` counts
//! a caller over every replica (CORE-10).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{
    EngineBuilder, MemorySecretStore, NodeContext, NodeHandler, RunJournal, SqlGateway, TraceQuery,
    TraceStore,
};
use blok_http::{http_binding, validate_auth_bindings};
use blok_store_sql::SqlStore;
use blok_triggers::{AxumHttpConfig, McpConfig, McpServer, build_http_router, mcp_axum_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const WHO: &str = "workflows/who@1";

/// `keys/verify@1`: `hpk_<name>` is the caller `<name>`; `hpk_down` finds the database gone.
struct Keys(NodeContract);

#[async_trait]
impl NodeHandler for Keys {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let id = &self.0.id;
        let key = input["credential"].as_str().unwrap_or_default();
        match key.strip_prefix("hpk_") {
            Some("down") => Err(BlokError::unexpected("the database is gone", id)),
            Some(name) => Ok(json!({ "subject": name, "roles": ["seller"] })),
            None => Err(BlokError::business("unknown_key", "No such key.", id)),
        }
    }
}

/// `t/echo@1`: answers what it was given and counts its runs.
struct Echo(NodeContract, AtomicU32);

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "who": input.get("who").cloned().unwrap_or(Value::Null) }))
    }
}

fn contract(raw: Value) -> NodeContract {
    serde_json::from_value(raw).unwrap()
}

fn keys() -> Arc<Keys> {
    Arc::new(Keys(contract(json!({
        "id": "keys/verify@1",
        "input": { "type": "object", "additionalProperties": false, "required": ["credential"],
            "properties": { "credential": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["subject"],
            "properties": { "subject": { "type": "string" },
                "roles": { "type": "array", "items": { "type": "string" } } } },
        "errors": ["unknown_key"],
        "effects": ["db.read"]
    }))))
}

fn signed() -> Arc<Signed> {
    let mut raw = serde_json::to_value(&keys().0).unwrap();
    raw["id"] = json!("keys/signed@1");
    raw["connections"] = json!({ "key": { "provider": "jwt" } });
    Arc::new(Signed(contract(raw)))
}

fn echo() -> Arc<Echo> {
    let raw = json!({
        "id": "t/echo@1",
        "input": { "type": "object", "properties": { "who": { "type": ["string", "null"] } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["who"],
            "properties": { "who": { "type": ["string", "null"] } } }
    });
    Arc::new(Echo(contract(raw), AtomicU32::new(0)))
}

struct Server {
    http: Router,
    mcp: Router,
    echo: Arc<Echo>,
}

impl Server {
    fn runs(&self) -> u32 {
        self.echo.1.load(Ordering::SeqCst)
    }

    /// `GET /who` as `bearer`, from `ip`.
    async fn get(&self, bearer: Option<&str>, ip: &str) -> (StatusCode, Value) {
        let req = Request::builder().method("GET").uri("/who");
        send(&self.http, req, bearer, ip, Body::empty()).await
    }

    /// The `who` tool as `bearer`: its text, or the JSON-RPC error's code.
    async fn tool(&self, bearer: Option<&str>, ip: &str) -> Result<Value, i64> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "who", "arguments": {} } });
        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json");
        let (_, answer) = send(&self.mcp, req, bearer, ip, Body::from(body.to_string())).await;
        match answer["error"]["code"].as_i64() {
            Some(code) => Err(code),
            None => Ok(serde_json::from_str(
                answer["result"]["content"][0]["text"].as_str().unwrap(),
            )
            .unwrap()),
        }
    }
}

async fn send(
    app: &Router,
    mut req: axum::http::request::Builder,
    bearer: Option<&str>,
    ip: &str,
    body: Body,
) -> (StatusCode, Value) {
    req = req.header("x-forwarded-for", ip);
    if let Some(token) = bearer {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// One replica over `store`, its route and its tool guarded alike.
fn server(store: &Arc<SqlStore>, with_db: bool, auth: &Value, limit: Option<&Value>) -> Server {
    let mut guards = json!({ "auth": auth });
    if let Some(limit) = limit {
        guards["rateLimit"] = limit.clone();
    }
    let mut http = guards.clone();
    http["method"] = json!("GET");
    http["path"] = json!("/who");
    http["errorBody"] = json!({ "codes": {
        "project_required": { "status": 400 }, "project_not_found": { "status": 404 } } });
    let wf: Workflow = serde_json::from_value(json!({
        "name": "who",
        "description": "Says who is calling.",
        "trigger": { "http": http, "mcp": guards },
        "steps": [{ "name": "say", "node": "t/echo@1", "inputs": { "who": "${auth.subject}" } }],
        "result": "${say}"
    }))
    .unwrap();
    let echo = echo();
    let mut secrets = MemorySecretStore::new();
    let signing = BTreeMap::from([("secret".to_owned(), "s3".to_owned())]);
    secrets.insert("signing", signing);
    let mut builder = EngineBuilder::new()
        .node(keys())
        .node(signed())
        .node(Arc::new(Projects(projects())))
        .node(Arc::new(Doors(doors())))
        .secrets(Arc::new(secrets))
        .node(Arc::clone(&echo) as Arc<dyn NodeHandler>)
        .workflow(WHO, wf.clone())
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(store) as Arc<dyn TraceStore>);
    if with_db {
        builder = builder.sql(Arc::clone(store) as Arc<dyn SqlGateway>);
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let binding = http_binding(WHO, &wf, &BTreeMap::new()).unwrap().unwrap();
    validate_auth_bindings(std::slice::from_ref(&binding), None).unwrap();
    let http = build_http_router(vec![binding], &engine, &AxumHttpConfig::default());
    let tools = [(WHO.to_owned(), wf)];
    let mcp = McpServer::from_workflows(engine, &tools, &shapes, McpConfig::default()).unwrap();
    Server {
        http,
        mcp: mcp_axum_router(Arc::new(mcp)),
        echo,
    }
}

/// `keys/signed@1`: takes the credential that is its connection's `secret`.
struct Signed(NodeContract);

#[async_trait]
impl NodeHandler for Signed {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let secret = ctx.connections.get("key").and_then(|c| c.get("secret"));
        if secret.map(String::as_str) == input["credential"].as_str() {
            Ok(json!({ "subject": "signed" }))
        } else {
            Err(BlokError::business(
                "unknown_key",
                "No such key.",
                &self.0.id,
            ))
        }
    }
}

/// `projects/verify@1`: `hpk_<name>` is the caller `<name>/<project>` in their own project `p-<name>`.
struct Projects(NodeContract);

fn projects() -> NodeContract {
    let mut raw = serde_json::to_value(&keys().0).unwrap();
    raw["id"] = json!("projects/verify@1");
    raw["input"]["required"] = json!(["credential", "headers"]);
    raw["input"]["properties"]["headers"] = json!({ "type": "object", "additionalProperties": false,
        "properties": { "x-project": { "type": "string" } } });
    raw["errors"] = json!(["project_required", "project_not_found"]);
    contract(raw)
}

#[async_trait]
impl NodeHandler for Projects {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let refuse = |code: &str| Err(BlokError::business(code, "No.", &self.0.id));
        let name = input["credential"]
            .as_str()
            .unwrap()
            .trim_start_matches("hpk_");
        match input["headers"]["x-project"].as_str() {
            None => refuse("project_required"),
            Some(project) if project == format!("p-{name}") => {
                Ok(json!({ "subject": format!("{name}/{project}") }))
            }
            Some(_) => refuse("project_not_found"),
        }
    }
}

/// `doors/verify@1`: `hpk_<name>` is the caller `<name>@<address>`, from one address only.
struct Doors(NodeContract);

fn doors() -> NodeContract {
    let mut raw = serde_json::to_value(&keys().0).unwrap();
    raw["id"] = json!("doors/verify@1");
    raw["input"]["required"] = json!(["credential", "ip"]);
    raw["input"]["properties"]["ip"] = json!({ "type": "string" });
    contract(raw)
}

#[async_trait]
impl NodeHandler for Doors {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        match input["ip"].as_str() {
            Some(ip) if ip == IP => Ok(json!({ "subject": format!("alice@{ip}") })),
            _ => Err(BlokError::business("unknown_key", "No.", &self.0.id)),
        }
    }
}

async fn memory() -> Arc<SqlStore> {
    Arc::new(SqlStore::in_memory_sqlite().await.unwrap())
}

const IP: &str = "203.0.113.7";

#[tokio::test]
async fn an_apps_key_is_the_principal_and_a_refused_one_starts_no_run() {
    let store = memory().await;
    let auth = json!({ "mode": "optional", "verify": "keys/verify@1" });
    let app = server(&store, true, &auth, None);

    let (status, body) = app.get(Some("hpk_alice"), IP).await;
    assert_eq!((status, &body["who"]), (StatusCode::OK, &json!("alice")));
    assert_eq!(app.tool(Some("hpk_bob"), IP).await.unwrap()["who"], "bob");
    // No credential: an anonymous caller, as before.
    let (status, body) = app.get(None, IP).await;
    assert_eq!((status, &body["who"]), (StatusCode::OK, &Value::Null));
    assert_eq!(app.runs(), 3);

    let (status, body) = app.get(Some("stolen"), IP).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthenticated");
    assert!(
        !body.to_string().contains("stolen"),
        "never echoes the key: {body}"
    );
    assert_eq!(app.tool(Some("stolen"), IP).await, Err(-32001));
    // The check itself failed: the caller may retry, and is not told its key is wrong.
    let (status, body) = app.get(Some("hpk_down"), IP).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "auth_unavailable");
    assert_eq!(app.tool(Some("hpk_down"), IP).await, Err(-32004));

    assert_eq!(app.runs(), 3, "a refused credential runs nothing");
    let traced = store.query_runs(&TraceQuery::default()).await.unwrap();
    assert_eq!(traced.len(), 3, "nor leaves a run in the trace: {traced:?}");
}

#[tokio::test]
async fn a_required_route_takes_a_key_with_no_host_sign_in_and_checks_its_roles() {
    let store = memory().await;
    let seller = json!({ "mode": "required", "verify": "keys/verify@1", "roles": ["seller"] });
    let app = server(&store, true, &seller, None);
    assert_eq!(app.get(Some("hpk_alice"), IP).await.0, StatusCode::OK);
    assert_eq!(app.get(None, IP).await.0, StatusCode::UNAUTHORIZED);

    let admin = json!({ "mode": "required", "verify": "keys/verify@1", "roles": ["admin"] });
    let app = server(&store, true, &admin, None);
    assert_eq!(
        app.get(Some("hpk_alice"), IP).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(app.tool(Some("hpk_alice"), IP).await, Err(-32003));
}

#[tokio::test]
async fn sellers_behind_one_address_have_their_own_allowance() {
    let store = memory().await;
    let auth = json!({ "mode": "optional", "verify": "keys/verify@1" });
    let app = server(
        &store,
        true,
        &auth,
        Some(&json!({ "limit": 1, "per": "1h" })),
    );
    for name in ["hpk_alice", "hpk_bob"] {
        assert!(app.tool(Some(name), IP).await.is_ok(), "{name}");
        assert_eq!(app.tool(Some(name), IP).await, Err(-32029), "{name}");
    }
}

#[tokio::test]
async fn a_shared_limit_counts_every_replica() {
    let store = memory().await;
    let auth = json!({ "mode": "optional", "verify": "keys/verify@1" });
    let limit = json!({ "limit": 3, "per": "1h", "shared": true });
    let replicas: Vec<Server> = (0..3)
        .map(|_| server(&store, true, &auth, Some(&limit)))
        .collect();
    let mut passed = 0;
    for app in replicas.iter().cycle().take(9) {
        let (status, body) = app.get(Some("hpk_alice"), IP).await;
        if status == StatusCode::OK {
            passed += 1;
        } else {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
        }
    }
    assert_eq!(passed, 3, "three replicas, one allowance");
    assert_eq!(
        replicas[1].get(Some("hpk_bob"), IP).await.0,
        StatusCode::OK,
        "another caller has its own"
    );

    // The same limit kept by each replica lets three times as many through.
    let own = json!({ "limit": 3, "per": "1h" });
    let mut passed = 0;
    for app in &[(); 3].map(|()| server(&store, true, &auth, Some(&own))) {
        for _ in 0..4 {
            passed += u32::from(app.get(Some("hpk_alice"), IP).await.0 == StatusCode::OK);
        }
    }
    assert_eq!(passed, 9);
}

#[tokio::test]
async fn without_a_database_each_replica_still_counts_alone() {
    let store = memory().await;
    let auth = json!({ "mode": "optional", "verify": "keys/verify@1" });
    let limit = json!({ "limit": 1, "per": "1h", "shared": true });
    let app = server(&store, false, &auth, Some(&limit));
    assert_eq!(app.get(Some("hpk_alice"), IP).await.0, StatusCode::OK);
    assert_eq!(
        app.get(Some("hpk_alice"), IP).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// BLOK-281: the check reads its secret from the connection the trigger binds, over HTTP and MCP.
#[tokio::test]
async fn a_check_reads_its_secret_from_a_bound_connection() {
    let store = memory().await;
    let auth = json!({ "mode": "required",
        "verify": { "node": "keys/signed@1", "connect": { "key": "signing" } } });
    let app = server(&store, true, &auth, None);
    let (status, body) = app.get(Some("s3"), IP).await;
    assert_eq!((status, &body["who"]), (StatusCode::OK, &json!("signed")));
    assert_eq!(app.tool(Some("s3"), IP).await.unwrap()["who"], "signed");
    assert_eq!(app.get(Some("other"), IP).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.tool(Some("other"), IP).await, Err(-32001));
    assert_eq!(app.runs(), 2);
}

/// BLOK-303: the key comes in a header of the client's own, which signs the request in alone; a
/// request without it still goes by its Bearer token.
#[tokio::test]
async fn a_key_in_its_own_header_is_the_caller() {
    let store = memory().await;
    let auth = json!({ "mode": "required", "verify": "keys/verify@1", "header": "X-Api-Key" });
    let app = server(&store, true, &auth, None);
    let get = async |bearer: Option<&str>, key: &str| {
        let req = Request::builder()
            .method("GET")
            .uri("/who")
            .header("x-api-key", key);
        send(&app.http, req, bearer, IP, Body::empty()).await
    };
    let tool = async |key: &str| {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "who", "arguments": {} } });
        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("x-api-key", key);
        let body = Body::from(body.to_string());
        send(&app.mcp, req, None, IP, body).await.1.to_string()
    };

    let (status, body) = get(None, "hpk_alice").await;
    assert_eq!((status, &body["who"]), (StatusCode::OK, &json!("alice")));
    assert!(tool("hpk_alice").await.contains("alice"));
    // Both: the header is the caller, right or wrong.
    assert_eq!(get(Some("hpk_bob"), "hpk_alice").await.1["who"], "alice");
    let refused = get(Some("hpk_bob"), "stolen").await;
    assert_eq!(refused.0, StatusCode::UNAUTHORIZED);
    assert!(!refused.1.to_string().contains("stolen"), "{}", refused.1);
    assert!(tool("stolen").await.contains("-32001"));
    // Without the header, the Bearer token, or nobody.
    assert_eq!(app.get(Some("hpk_bob"), IP).await.1["who"], "bob");
    assert_eq!(app.get(None, IP).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.runs(), 4);
}

/// BLOK-366: a scheme of the client's own (`ApiKey ..`) reaches the check, with the whole header.
#[tokio::test]
async fn a_check_may_read_the_whole_authorization_header() {
    let store = memory().await;
    let auth = json!({ "mode": "required", "verify": "keys/verify@1", "header": "authorization" });
    let app = server(&store, true, &auth, None);
    let get = async |value: &str| {
        let req = Request::builder()
            .uri("/who")
            .header("authorization", value);
        send(&app.http, req, None, IP, Body::empty()).await
    };
    assert_eq!(get("hpk_alice").await.1["who"], "alice");
    // The node is given the scheme too, and this one takes a bare key only.
    assert_eq!(get("Bearer hpk_alice").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.get(None, IP).await.0, StatusCode::UNAUTHORIZED);
}

/// BLOK-316: the key says who calls, a header for which project, and the node gets both.
#[tokio::test]
async fn a_check_reads_the_headers_the_trigger_names() {
    let store = memory().await;
    let auth = json!({ "mode": "required",
        "verify": { "node": "projects/verify@1", "headers": ["X-Project"] } });
    let app = server(&store, true, &auth, None);
    let get = async |project: Option<&str>| {
        // The node's closed input takes no other header.
        let mut req = Request::builder().uri("/who").header("x-other", "1");
        if let Some(project) = project {
            req = req.header("x-project", project);
        }
        send(&app.http, req, Some("hpk_alice"), IP, Body::empty()).await
    };
    let (status, body) = get(Some("p-alice")).await;
    let who = json!("alice/p-alice");
    assert_eq!((status, &body["who"]), (StatusCode::OK, &who));
    assert_eq!(get(None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get(Some("p-bob")).await.0, StatusCode::NOT_FOUND);
    // An MCP tool's check gets them too.
    assert_eq!(app.tool(Some("hpk_alice"), IP).await, Err(-32001));
    assert_eq!(app.runs(), 1);
}

/// BLOK-335: a key that works from some addresses only: the node gets the one `request.ip` reads.
#[tokio::test]
async fn a_check_reads_the_callers_address() {
    let store = memory().await;
    let auth = json!({ "mode": "required",
        "verify": { "node": "doors/verify@1", "ip": true } });
    let app = server(&store, true, &auth, None);
    let who = json!(format!("alice@{IP}"));
    let (status, body) = app.get(Some("hpk_alice"), IP).await;
    assert_eq!((status, &body["who"]), (StatusCode::OK, &who));
    assert_eq!(app.tool(Some("hpk_alice"), IP).await.unwrap()["who"], who);
    let elsewhere = "203.0.113.200";
    let refused = app.get(Some("hpk_alice"), elsewhere).await;
    assert_eq!(refused.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.tool(Some("hpk_alice"), elsewhere).await, Err(-32001));
    // No address to give: the check is not asked, and nobody gets in.
    assert_eq!(
        app.get(Some("hpk_alice"), "not an address").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(app.runs(), 2);
}
