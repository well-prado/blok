//! `POST /mcp` as an app's agent meets it: the request's headers reach the tool's workflow (an
//! API key resolved by the app), `trigger.mcp.rateLimit` bounds calls, and `ping` and
//! notifications answer as the MCP spec says.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler, RunJournal};
use blok_store_memory::MemoryStore;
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
async fn a_route_with_a_response_answers_the_tool_with_its_result_only() {
    let (id, mut wf) = tool("whoami", &json!({ "auth": { "mode": "optional" } }));
    let both = json!({
        "http": { "method": "GET", "path": "/whoami" },
        "mcp": { "auth": { "mode": "optional" } }
    });
    wf.trigger = Some(serde_json::from_value(both).unwrap());
    wf.response =
        Some(serde_json::from_value(json!({ "headers": { "X-Echo": "${say.echo}" } })).unwrap());
    let app = mcp_axum_router(Arc::new(server(&[(id, wf)]).unwrap()));
    let (_, body) = post(&app, &call(1, "whoami"), &[("authorization", "Bearer k")]).await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        json!({ "echo": "Bearer k" })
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

/// Charges once per call it receives; the first call fails as a provider timeout (retryable).
struct Charge {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
}

#[async_trait]
impl NodeHandler for Charge {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(BlokError::timeout("pay/charge@1"));
        }
        Ok(json!({ "charged": input["cents"] }))
    }
}

#[tokio::test]
async fn an_idempotent_tool_charges_once_however_often_the_agent_calls() {
    let calls = Arc::new(AtomicU32::new(0));
    let inp = BTreeMap::from([("cents".to_owned(), JsonSchema::kind("integer"))]);
    let out = BTreeMap::from([("charged".to_owned(), JsonSchema::kind("integer"))]);
    let mut contract = NodeContract::new(
        "pay/charge@1",
        JsonSchema::object(inp, vec!["cents".to_owned()]),
        JsonSchema::object(out, vec!["charged".to_owned()]).closed(),
    );
    contract.effects = vec!["network".to_owned()];
    let wf: Workflow = serde_json::from_value(json!({
        "name": "charge",
        "description": "Charges an order.",
        "trigger": { "mcp": { "idempotent": true } },
        "steps": [{ "name": "pay", "node": "pay/charge@1", "inputs": { "cents": "${request.body.cents}" } }]
    }))
    .unwrap();
    let workflows = [("workflows/charge@1".to_owned(), wf)];
    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(Charge {
            contract,
            calls: Arc::clone(&calls),
        }))
        .workflow(&workflows[0].0, workflows[0].1.clone())
        .journal(Arc::new(MemoryStore::new()) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let server =
        McpServer::from_workflows(Arc::new(engine), &workflows, &shapes, McpConfig::default());
    let app = mcp_axum_router(Arc::new(server.unwrap()));
    let pay = |id: u32, cents: u32| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "charge", "arguments": { "cents": cents } } })
    };
    let text = |answer: &Value| -> Value {
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    // The provider times out: the run goes on, and the agent hears so, not an error.
    let (_, first) = post(&app, &pay(1, 990), &[]).await;
    assert_eq!(first["result"]["isError"], false, "{first}");
    let pending = text(&first);
    assert_eq!(pending["status"], "retrying", "{pending}");
    let run_id = pending["runId"].as_str().unwrap().to_owned();
    assert!(run_id.starts_with("mcp:charge:"), "{run_id}");

    // The agent calls again: the same run finishes; again: its answer, no third charge.
    for id in [2, 3] {
        let (_, again) = post(&app, &pay(id, 990), &[]).await;
        assert_eq!(text(&again), json!({ "charged": 990 }), "{again}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one timeout, one charge");

    // Other arguments are another charge.
    let (_, other) = post(&app, &pay(4, 1500), &[]).await;
    assert_eq!(text(&other), json!({ "charged": 1500 }));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
