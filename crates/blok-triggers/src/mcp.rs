//! MCP (Model Context Protocol) JSON-RPC 2.0 adapter exposing Blok workflows as typed tools.
//!
//! Enforces `AuthPolicy` and `rateLimit` when declared on `trigger.mcp` and returns structured
//! JSON-RPC errors. A tool's workflow gets the same `request` an http route does (headers too).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use blok_domain::{
    AuthMode, AuthPolicy, BlokError, CODE_LEASE_LOST, CODE_WORKFLOW_SUSPENDED, Principal, Workflow,
    WorkflowShape, tool_name,
};
use blok_engine::{CODE_RUN_KEY_BUSY, CODE_RUN_RETRYING, CallOptions, Clock, Engine, SystemClock};
use blok_http::{
    Authenticator, CredentialError, HeaderValue, HttpRequest, RateLimiter, build_request_payload,
    header_credential, verify_credential,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// Metadata for a single exposed MCP tool derived from a `Workflow`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDef {
    pub name: String,
    pub workflow_id: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip)]
    pub auth: Option<AuthPolicy>,
    #[serde(skip)]
    pub rate_limit: Option<Arc<RateLimiter>>,
    #[serde(skip)]
    pub idempotent: bool,
}

/// Configuration for `McpServer`.
#[derive(Clone)]
pub struct McpConfig {
    pub server_name: String,
    pub server_version: String,
    pub authenticator: Option<Arc<dyn Authenticator>>,
}

impl std::fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfig")
            .field("server_name", &self.server_name)
            .field("server_version", &self.server_version)
            .finish_non_exhaustive()
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            server_name: "blok-mcp".to_owned(),
            server_version: "3.0.0".to_owned(),
            authenticator: None,
        }
    }
}

/// Framework-agnostic MCP JSON-RPC 2.0 handler.
pub struct McpServer {
    engine: Arc<Engine>,
    config: McpConfig,
    tools: BTreeMap<String, McpToolDef>,
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

impl McpServer {
    /// One tool per workflow with `trigger.mcp`; an error names a workflow whose `rateLimit` is invalid.
    pub fn from_workflows(
        engine: Arc<Engine>,
        workflows: &[(String, Workflow)],
        shapes: &BTreeMap<String, WorkflowShape>,
        config: McpConfig,
    ) -> Result<Self, String> {
        let mut tools = BTreeMap::new();
        for (wf_id, wf) in workflows {
            let Some(mcp) = wf.trigger.as_ref().and_then(|t| t.mcp.as_ref()) else {
                continue;
            };
            let name = tool_name(wf_id, wf);
            let description = mcp
                .description
                .clone()
                .or_else(|| wf.description.clone())
                .unwrap_or_else(|| wf.name.clone());
            let input_schema = shapes
                .get(wf_id)
                .and_then(|s| s.request.properties.as_ref()?.get("body"))
                .and_then(|body| serde_json::to_value(body).ok())
                .unwrap_or_else(|| json!({ "type": "object" }));
            let rate_limit = mcp
                .rate_limit
                .as_ref()
                .map(RateLimiter::new)
                .transpose()
                .map_err(|why| format!("{wf_id}: {why}"))?
                .map(Arc::new);
            tools.insert(
                name.clone(),
                McpToolDef {
                    name,
                    workflow_id: wf_id.clone(),
                    description,
                    input_schema,
                    auth: mcp.auth.clone(),
                    rate_limit,
                    idempotent: mcp.idempotent,
                },
            );
        }
        Ok(Self {
            engine,
            config,
            tools,
        })
    }

    pub fn tools(&self) -> Vec<&McpToolDef> {
        self.tools.values().collect()
    }

    /// Processes a JSON-RPC 2.0 MCP envelope (`initialize`, `ping`, `tools/list`, `tools/call`),
    /// or a batch of them in order. `None` when nothing needs an answer, as for notifications and
    /// responses (HTTP 202). `client_ip` names an anonymous caller for `rateLimit`.
    pub async fn handle_rpc(
        &self,
        envelope: Value,
        headers: &BTreeMap<String, HeaderValue>,
        client_ip: Option<&str>,
    ) -> Option<Value> {
        let Value::Array(batch) = envelope else {
            return self.handle_one(envelope, headers, client_ip).await;
        };
        if batch.is_empty() {
            return Some(rpc_error(
                &Value::Null,
                -32600,
                "Invalid JSON-RPC 2.0 request: the batch is empty.",
            ));
        }
        // One HTTP request must not start an unbounded number of runs.
        if batch.len() > MAX_BATCH {
            return Some(rpc_error(
                &Value::Null,
                -32600,
                &format!(
                    "Invalid JSON-RPC 2.0 request: a batch holds at most {MAX_BATCH} messages."
                ),
            ));
        }
        let mut answers = Vec::new();
        for message in batch {
            answers.extend(self.handle_one(message, headers, client_ip).await);
        }
        (!answers.is_empty()).then_some(Value::Array(answers))
    }

    async fn handle_one(
        &self,
        envelope: Value,
        headers: &BTreeMap<String, HeaderValue>,
        client_ip: Option<&str>,
    ) -> Option<Value> {
        if needs_no_answer(&envelope) {
            return None;
        }
        let Ok(req) = serde_json::from_value::<JsonRpcRequest>(envelope) else {
            return Some(rpc_error(
                &Value::Null,
                -32600,
                "Invalid JSON-RPC 2.0 request.",
            ));
        };
        Some(match req.method.as_str() {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": self.config.server_name,
                        "version": self.config.server_version,
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": req.id, "result": {} }),
            "tools/list" => {
                let list: Vec<Value> = self
                    .tools
                    .values()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "inputSchema": t.input_schema,
                        })
                    })
                    .collect();
                json!({
                    "jsonrpc": "2.0",
                    "id": req.id,
                    "result": { "tools": list }
                })
            }
            "tools/call" => {
                self.handle_tool_call(&req.id, &req.params, headers, client_ip)
                    .await
            }
            other => rpc_error(&req.id, -32601, &format!("Method \"{other}\" not found.")),
        })
    }

    async fn handle_tool_call(
        &self,
        id: &Value,
        params: &Value,
        headers: &BTreeMap<String, HeaderValue>,
        client_ip: Option<&str>,
    ) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return rpc_error(id, -32602, "Missing required parameter \"name\".");
        };
        let Some(tool) = self.tools.get(name) else {
            return rpc_error(id, -32602, &format!("Unknown MCP tool \"{name}\"."));
        };
        let request = HttpRequest {
            method: "POST".to_owned(),
            headers: headers.clone(),
            body: params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({})),
            ..HttpRequest::default()
        };
        let principal = match self.authorize_tool(tool, &request, client_ip).await {
            Ok(p) => p,
            Err((code, msg)) => return rpc_error(id, code, &msg),
        };
        if let Some(limiter) = &tool.rate_limit
            && let Some(seconds) = limiter
                .admit(
                    &self.engine,
                    &tool.workflow_id,
                    (principal.as_ref(), client_ip),
                    SystemClock.now_ms(),
                )
                .await
        {
            return rate_limited(id, seconds);
        }
        let run_id = tool
            .idempotent
            .then(|| idempotent_run_id(tool, principal.as_ref(), &request));
        let opts = CallOptions {
            auth: principal,
            run_id: run_id.clone(),
            // The run's stored output answers the same call again.
            run_key: run_id.clone(),
            ..CallOptions::default()
        };
        let outcome = self
            .engine
            .call_with_options(&tool.workflow_id, build_request_payload(&request), opts)
            .await;
        tool_result(id, outcome, run_id.as_deref())
    }

    async fn authorize_tool(
        &self,
        tool: &McpToolDef,
        req: &HttpRequest,
        client_ip: Option<&str>,
    ) -> Result<Option<Principal>, (i64, String)> {
        let Some(policy) = &tool.auth else {
            return Ok(None);
        };
        if policy.mode == AuthMode::Public {
            return Ok(None);
        }
        let mut principal = match &self.config.authenticator {
            Some(auth) if header_credential(policy, req).is_none() => auth.authenticate(req).await,
            _ => None,
        };
        if principal.is_none() {
            principal = verify_credential(policy, &self.engine, req, client_ip)
                .await
                .map_err(|why| unverified(&why))?;
        }
        let Some(p) = principal else {
            return if policy.mode == AuthMode::Required {
                Err((-32001, "Authentication is required.".to_owned()))
            } else {
                Ok(None)
            };
        };
        if !p.has_any_role(&policy.roles) {
            return Err((-32003, "Insufficient role for this MCP tool.".to_owned()));
        }
        if !p.has_all_scopes(&policy.scopes) {
            return Err((-32003, "Insufficient scope for this MCP tool.".to_owned()));
        }
        Ok(Some(p))
    }
}

/// The JSON-RPC error of a credential the tool's `auth.verify` did not accept; no run starts.
fn unverified(why: &CredentialError) -> (i64, String) {
    match why {
        CredentialError::Refused(_) => (-32001, "The credential was refused.".to_owned()),
        CredentialError::Unavailable => (
            -32004,
            "The credential could not be checked. Try again.".to_owned(),
        ),
    }
}

/// Most messages one JSON-RPC batch may hold.
const MAX_BATCH: usize = 32;

/// Mounts `McpServer` onto an `axum::Router` at `POST /mcp`.
pub fn mcp_axum_router(server: Arc<McpServer>) -> Router {
    Router::new()
        .route("/mcp", post(handle_mcp_http))
        .with_state(server)
}

async fn handle_mcp_http(
    State(server): State<Arc<McpServer>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let header_map = crate::http_axum::build_headers_map(&headers);
    let ip = crate::http_axum::caller_addr(peer.as_ref(), &headers).map(blok_http::rate_limit_key);
    match server.handle_rpc(body, &header_map, ip.as_deref()).await {
        Some(answer) => Json(answer).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// A notification (a method, no `id`) or a response (an `id` with `result` or `error`, no method):
/// JSON-RPC answers neither, and MCP's HTTP transport acknowledges them with 202 and no body.
fn needs_no_answer(envelope: &Value) -> bool {
    let Some(msg) = envelope.as_object() else {
        return false;
    };
    let has = |key: &str| msg.contains_key(key);
    if has("method") {
        !has("id")
    } else {
        has("id") && (has("result") || has("error"))
    }
}

/// A route's `response` wraps its result in the `$http` envelope; a tool answers with the result.
fn body_of(mut output: Value) -> Value {
    match output.get_mut("$http") {
        Some(http) => http.get_mut("body").map(Value::take).unwrap_or_default(),
        None => output,
    }
}

/// A tool call's answer: the output, the run still under way (an http route's 202), or the error.
fn tool_result(id: &Value, outcome: Result<Value, BlokError>, run_id: Option<&str>) -> Value {
    let (text, is_error) = match outcome {
        Ok(output) => (body_of(output), false),
        Err(err) => {
            pending(&err, run_id).map_or_else(|| (public_error(&err), true), |p| (p, false))
        }
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": text.to_string() }],
            "isError": is_error,
        }
    })
}

/// A run that goes on (waiting, released for a retry, or held by another call of the same
/// arguments): the caller gets its id, never an error it would answer with a second run.
fn pending(err: &BlokError, run_id: Option<&str>) -> Option<Value> {
    let status = match err.code.as_str() {
        CODE_WORKFLOW_SUSPENDED => "suspended",
        CODE_RUN_RETRYING => "retrying",
        CODE_LEASE_LOST | CODE_RUN_KEY_BUSY => "running",
        _ => return None,
    };
    let details = err.extra.as_ref().and_then(|ex| ex.details.as_ref());
    let run = details
        .and_then(|d| d.get("runId"))
        .cloned()
        .or_else(|| run_id.map(Value::from))
        .unwrap_or(Value::Null);
    let mut out = json!({ "status": status, "runId": run });
    if let Some(at) = details.and_then(|d| d.get("wakeupAtMs")) {
        out["wakeupAtMs"] = at.clone();
    }
    Some(out)
}

fn public_error(err: &BlokError) -> Value {
    let message = if err.category == blok_domain::ErrorCategory::Internal {
        "Internal server error."
    } else {
        err.message.as_str()
    };
    json!({ "error": err.code, "message": message })
}

/// The run one call of an `idempotent` tool is: the tool, the caller and the arguments (and an
/// `Idempotency-Key` header, when a client sends one), hashed. The journal replays a finished run.
fn idempotent_run_id(
    tool: &McpToolDef,
    principal: Option<&Principal>,
    request: &HttpRequest,
) -> String {
    let key = request
        .headers
        .get("idempotency-key")
        .and_then(HeaderValue::first);
    let tenant = principal.and_then(|p| p.tenant_id.as_deref());
    let subject = principal.map(|p| p.subject.as_str());
    let seed = json!([tool.name, tenant, subject, key, request.body]);
    let digest = Sha256::digest(seed.to_string().as_bytes());
    let hex = digest
        .iter()
        .take(16)
        .fold(String::with_capacity(32), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
    format!("mcp:{}:{hex}", tool.name)
}

/// A call over its tool's `rateLimit`: no run starts.
fn rate_limited(id: &Value, seconds: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32029,
            "message": format!("Too many requests. Try again in {seconds} s."),
            "data": { "error": "rate_limited", "retryAfter": seconds }
        }
    })
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
