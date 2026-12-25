//! `POST /mcp` for agents that sign in by themselves (BLOK-363): blok.json `mcp` refuses a caller
//! with the HTTP status and `WWW-Authenticate` the MCP authorization spec asks for, says what the
//! server and its tools are, and a tool may answer a text or a refusal of its own.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_triggers::{McpConfig, McpServer, mcp_axum_router};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The app's own tokens: "good" has every scope, "narrow" none, "down" cannot be checked.
struct Verify(NodeContract, Arc<AtomicU32>);

#[async_trait]
impl NodeHandler for Verify {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        let fail =
            |code: &str, category| Err(BlokError::new(code, "No.", "keys/verify@1", category));
        match input["credential"].as_str() {
            Some("good") => Ok(json!({ "subject": "ana", "scopes": ["runs"] })),
            Some("narrow") => Ok(json!({ "subject": "bia", "scopes": [] })),
            Some("down") => fail("boom", ErrorCategory::Internal),
            _ => fail("bad_key", ErrorCategory::Permission),
        }
    }
}

struct App {
    router: Router,
    verified: Arc<AtomicU32>,
}

/// An app whose tools are `tools` (name to trigger and result), under blok.json `mcp`.
fn app(mcp: &Value, tools: &[(&str, Value, Value)]) -> App {
    let verified = Arc::new(AtomicU32::new(0));
    let contract = serde_json::from_value(json!({
        "id": "keys/verify@1", "input": { "type": "object" }, "errors": ["bad_key"],
        "output": { "type": "object", "properties": { "subject": { "type": "string" } }, "required": ["subject"] }
    }))
    .unwrap();
    let server: blok_domain::McpServerConfig = serde_json::from_value(mcp.clone()).unwrap();
    let workflows: Vec<(String, Workflow)> = tools
        .iter()
        .map(|(name, trigger, result)| {
            let wf = json!({
                "name": name, "description": "Answers.", "trigger": { "mcp": trigger },
                "steps": [{ "name": "said", "node": "data/map@1", "inputs": { "value": { "got": "${request.body.n}" } } }],
                "result": result
            });
            let mut wf: Workflow = serde_json::from_value(wf).unwrap();
            server.lend_auth(wf.trigger.as_mut().unwrap().mcp.as_mut().unwrap()).unwrap();
            (format!("workflows/{name}@1"), wf)
        })
        .collect();
    let mut builder = EngineBuilder::new().node(Arc::new(Verify(contract, Arc::clone(&verified))));
    for (id, wf) in &workflows {
        builder = builder.workflow(id, wf.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    let config = McpConfig {
        server,
        ..McpConfig::default()
    };
    let server = McpServer::from_workflows(Arc::new(engine), &workflows, &shapes, config).unwrap();
    App {
        router: mcp_axum_router(Arc::new(server)),
        verified,
    }
}

impl App {
    async fn send(&self, body: String, token: Option<&str>) -> (u16, HeaderMap, Value) {
        let mut req = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("host", "app.example")
            .header("x-forwarded-proto", "https");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let req = req.body(Body::from(body)).unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = res.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (parts.status.as_u16(), parts.headers, body)
    }

    async fn rpc(
        &self,
        method: &str,
        params: Value,
        token: Option<&str>,
    ) -> (u16, HeaderMap, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        self.send(body.to_string(), token).await
    }

    async fn call(
        &self,
        tool: &str,
        arguments: Value,
        token: Option<&str>,
    ) -> (u16, HeaderMap, Value) {
        let params = json!({ "name": tool, "arguments": arguments });
        self.rpc("tools/call", params, token).await
    }
}

const METADATA: &str = "/.well-known/oauth-protected-resource/mcp";

fn guarded() -> Value {
    json!({ "auth": { "mode": "required", "verify": "keys/verify@1" }, "resourceMetadata": METADATA })
}

fn challenge(headers: &HeaderMap) -> &str {
    headers["www-authenticate"].to_str().unwrap()
}

#[tokio::test]
async fn a_caller_without_a_good_token_is_told_where_to_sign_in() {
    let app = app(&guarded(), &[("a", json!({}), json!("${said}"))]);
    let here = format!("resource_metadata=\"https://app.example{METADATA}\"");
    for (method, params) in [
        ("initialize", json!({})),
        ("tools/list", json!({})),
        ("tools/call", json!({ "name": "a" })),
    ] {
        let (status, headers, body) = app.rpc(method, params, None).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (401, &json!(-32001)),
            "{method}"
        );
        assert_eq!(body["id"], 7);
        assert_eq!(challenge(&headers), format!("Bearer {here}"));
    }
    // Before the body is read: one that is not JSON is told the same.
    assert_eq!(app.send("{not json".to_owned(), None).await.0, 401);
    assert_eq!(app.send("{not json".to_owned(), Some("good")).await.0, 400);

    let (status, headers, _) = app.rpc("tools/list", json!({}), Some("old")).await;
    assert_eq!(status, 401);
    assert_eq!(
        challenge(&headers),
        format!("Bearer error=\"invalid_token\", {here}")
    );

    let (status, headers, body) = app.rpc("tools/list", json!({}), Some("down")).await;
    assert_eq!((status, &body["error"]["code"]), (503, &json!(-32004)));
    assert!(!headers.contains_key("www-authenticate"));
}

#[tokio::test]
async fn a_tool_takes_the_caller_the_server_signed_in_and_may_ask_more_of_them() {
    let wide = json!({ "auth": { "mode": "required", "scopes": ["runs"] } });
    let app = app(
        &guarded(),
        &[
            ("a", json!({}), json!("${said}")),
            ("wide", wide, json!("${said}")),
        ],
    );
    let (status, _, body) = app.call("wide", json!({ "n": 1 }), Some("good")).await;
    assert_eq!(
        (status, &body["result"]["isError"]),
        (200, &json!(false)),
        "{body}"
    );
    assert_eq!(
        app.verified.load(Ordering::SeqCst),
        1,
        "one request, one check of its token"
    );

    assert_eq!(app.call("a", json!({}), Some("narrow")).await.0, 200);
    let (status, headers, body) = app.call("wide", json!({}), Some("narrow")).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!(-32003)));
    let asked = challenge(&headers);
    assert!(
        asked.starts_with("Bearer error=\"insufficient_scope\", scope=\"runs\", "),
        "{asked}"
    );
}

#[tokio::test]
async fn an_app_that_says_nothing_of_it_keeps_the_answer_it_had() {
    let auth = json!({ "auth": { "mode": "required", "verify": "keys/verify@1" } });
    let plain = app(&json!({}), &[("a", auth.clone(), json!("${said}"))]);
    let (status, headers, body) = plain.call("a", json!({}), None).await;
    assert_eq!((status, &body["error"]["code"]), (200, &json!(-32001)));
    assert!(!headers.contains_key("www-authenticate"));

    // With only the address, the open tools stay open and a guarded one says where to sign in.
    let mixed = app(
        &json!({ "resourceMetadata": "https://id.example/prm" }),
        &[
            ("a", auth, json!("${said}")),
            ("open", json!({}), json!("${said}")),
        ],
    );
    assert_eq!(mixed.call("open", json!({}), None).await.0, 200);
    let (status, headers, _) = mixed.call("a", json!({}), None).await;
    assert_eq!(status, 401);
    assert_eq!(
        challenge(&headers),
        "Bearer resource_metadata=\"https://id.example/prm\""
    );
}

#[tokio::test]
async fn the_server_and_its_tools_say_what_they_are() {
    let about =
        json!({ "name": "runs", "title": "Runs", "version": "2", "instructions": "Ask first." });
    let annotations = json!({ "readOnlyHint": true, "openWorldHint": false });
    let tool = json!({ "title": "Get run", "annotations": annotations });
    let app = app(
        &about,
        &[
            ("a", tool, json!("${said}")),
            ("b", json!({}), json!("${said}")),
        ],
    );
    for (asked, given) in [
        ("2025-03-26", "2025-03-26"),
        ("2025-06-18", "2025-06-18"),
        ("2031-01-01", "2025-11-25"),
    ] {
        let params = json!({ "protocolVersion": asked });
        let (_, _, body) = app.rpc("initialize", params, None).await;
        let said = &body["result"];
        assert_eq!(said["protocolVersion"], given);
        assert_eq!(
            said["serverInfo"],
            json!({ "name": "runs", "title": "Runs", "version": "2" })
        );
        assert_eq!(said["instructions"], "Ask first.");
    }
    let (_, _, body) = app.rpc("tools/list", json!({}), None).await;
    let tools = &body["result"]["tools"];
    assert_eq!(
        (&tools[0]["title"], &tools[0]["annotations"]),
        (&json!("Get run"), &annotations)
    );
    assert!(tools[1].get("title").is_none() && tools[1].get("annotations").is_none());
}

#[tokio::test]
async fn a_tool_shows_and_checks_the_schema_it_declares() {
    let schema = json!({
        "type": "object", "required": ["n"], "additionalProperties": false,
        "properties": {
            "n": { "type": "integer", "description": "How many." },
            "size": { "type": "string", "enum": ["s", "m"], "default": "m" }
        }
    });
    let app = app(
        &json!({}),
        &[(
            "a",
            json!({ "body": schema }),
            json!({ "size": "${request.body.size}" }),
        )],
    );
    let (_, _, body) = app.rpc("tools/list", json!({}), None).await;
    let shown = &body["result"]["tools"][0]["inputSchema"];
    assert_eq!(shown["properties"]["n"]["description"], "How many.");

    let (_, _, body) = app.call("a", json!({ "n": "two" }), None).await;
    assert_eq!(body["result"]["isError"], true, "{body}");
    let why: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(why["error"], "invalid_request");
    assert!(why["fields"]["n"].is_string(), "{why}");

    let (_, _, body) = app.call("a", json!({ "n": 2 }), None).await;
    assert_eq!(body["result"]["content"][0]["text"], r#"{"size":"m"}"#);
}

#[tokio::test]
async fn a_tool_answers_a_text_or_a_refusal_of_its_own() {
    let text = json!({ "$http": { "rawText": "Run 1\nis done." } });
    let no = json!({ "$http": { "status": 404, "rawText": "No such run. List them first." } });
    let app = app(
        &json!({}),
        &[("text", json!({}), text), ("no", json!({}), no)],
    );
    let (_, _, body) = app.call("text", json!({}), None).await;
    let result = &body["result"];
    assert_eq!(
        (&result["isError"], &result["content"][0]["text"]),
        (&json!(false), &json!("Run 1\nis done."))
    );
    let (status, _, body) = app.call("no", json!({}), None).await;
    let result = &body["result"];
    assert_eq!((status, &result["isError"]), (200, &json!(true)));
    assert_eq!(
        result["content"][0]["text"],
        "No such run. List them first."
    );
}
