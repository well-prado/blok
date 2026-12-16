//! `POST /mcp` as an app's agent meets it: the request's headers reach the tool's workflow (an
//! API key resolved by the app), `trigger.mcp.rateLimit` bounds calls, and `ping` and
//! notifications answer as the MCP spec says.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_triggers::{McpConfig, McpServer, mcp_axum_router};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Answers the `msg` it was given.
struct Echo(NodeContract);

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "echo": input["msg"] }))
    }
}

fn echo() -> Arc<Echo> {
    let inp = BTreeMap::from([("msg".to_owned(), JsonSchema::kind("string"))]);
    let out = BTreeMap::from([("echo".to_owned(), JsonSchema::kind("string"))]);
    Arc::new(Echo(NodeContract::new(
        "demo/echo@1",
        JsonSchema::object(inp, vec!["msg".to_owned()]),
        JsonSchema::object(out, vec!["echo".to_owned()]).closed(),
    )))
}

fn tool(name: &str, mcp: &Value) -> (String, Workflow) {
    let wf = json!({
        "name": name,
        "description": "Says who is calling.",
        "trigger": { "mcp": mcp },
        "steps": [{
            "name": "say",
            "node": "demo/echo@1",
            "inputs": { "msg": "${request.headers.authorization}" }
        }]
    });
    (
        format!("workflows/{name}@1"),
        serde_json::from_value(wf).unwrap(),
    )
}

fn server(workflows: &[(String, Workflow)]) -> Result<McpServer, String> {
    let mut builder = EngineBuilder::new().node(echo());
    for (id, wf) in workflows {
        builder = builder.workflow(id, wf.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    McpServer::from_workflows(Arc::new(engine), workflows, &shapes, McpConfig::default())
}

async fn post(app: &Router, body: &Value, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn call(id: u32, name: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": {} } })
}

#[tokio::test]
async fn a_tool_reads_the_request_headers_like_an_http_route() {
    let app = mcp_axum_router(Arc::new(
        server(&[tool("whoami", &json!({ "auth": { "mode": "optional" } }))]).unwrap(),
    ));
    let (status, body) = post(
        &app,
        &call(1, "whoami"),
        &[("authorization", "Bearer hpk_live_123")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], false, "{body}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        json!({ "echo": "Bearer hpk_live_123" })
    );
}

#[tokio::test]
async fn a_rate_limited_tool_refuses_the_caller_over_its_allowance() {
    let limited = json!({ "rateLimit": { "limit": 1, "per": "1h", "by": "ip" } });
    let app = mcp_axum_router(Arc::new(server(&[tool("limited", &limited)]).unwrap()));
    let alice = [
        ("x-forwarded-for", "203.0.113.1"),
        ("authorization", "Bearer k"),
    ];
    let (_, first) = post(&app, &call(1, "limited"), &alice).await;
    assert_eq!(first["result"]["isError"], false, "{first}");

    let (status, second) = post(&app, &call(2, "limited"), &alice).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["error"]["code"], -32029, "{second}");
    assert_eq!(second["error"]["data"]["error"], "rate_limited");
    assert!(second["error"]["data"]["retryAfter"].as_u64().unwrap() > 3_500);

    let bob = [
        ("x-forwarded-for", "203.0.113.2"),
        ("authorization", "Bearer k"),
    ];
    let (_, other) = post(&app, &call(3, "limited"), &bob).await;
    assert_eq!(
        other["result"]["isError"], false,
        "another caller has its own allowance: {other}"
    );

    let broken = json!({ "rateLimit": { "limit": 0, "per": "1m" } });
    let err = server(&[tool("broken", &broken)]).unwrap_err();
    assert!(err.contains("workflows/broken@1"), "{err}");
}

#[tokio::test]
async fn ping_and_notifications_answer_as_the_spec_says() {
    let app = mcp_axum_router(Arc::new(server(&[]).unwrap()));
    let (status, pong) = post(
        &app,
        &json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pong, json!({ "jsonrpc": "2.0", "id": 7, "result": {} }));

    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert_eq!(
        post(&app, &initialized, &[]).await,
        (StatusCode::ACCEPTED, Value::Null),
        "a notification gets 202 and no body"
    );
    let response = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
    assert_eq!(post(&app, &response, &[]).await.0, StatusCode::ACCEPTED);

    let (_, unknown) = post(
        &app,
        &json!({ "jsonrpc": "2.0", "id": 8, "method": "nope" }),
        &[],
    )
    .await;
    assert_eq!(unknown["error"]["code"], -32601);
}

#[tokio::test]
async fn a_batch_answers_each_request_in_order_and_skips_notifications() {
    let app = mcp_axum_router(Arc::new(server(&[]).unwrap()));
    let batch = json!([
        { "jsonrpc": "2.0", "id": 1, "method": "ping" },
        { "jsonrpc": "2.0", "method": "notifications/initialized" },
        { "jsonrpc": "2.0", "id": 2, "method": "tools/list" },
        [1]
    ]);
    let (status, answers) = post(&app, &batch, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answers[0],
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} })
    );
    assert_eq!(answers[1]["result"]["tools"], json!([]));
    assert_eq!(answers[2]["error"]["code"], -32600);
    assert_eq!(answers.as_array().unwrap().len(), 3, "{answers}");

    let only_notifications = json!([{ "jsonrpc": "2.0", "method": "notifications/initialized" }]);
    assert_eq!(
        post(&app, &only_notifications, &[]).await.0,
        StatusCode::ACCEPTED
    );
    let (_, empty) = post(&app, &json!([]), &[]).await;
    assert_eq!(empty["error"]["code"], -32600);
}
