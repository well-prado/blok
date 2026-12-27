//! MCP (Model Context Protocol) JSON-RPC 2.0 adapter exposing Blok workflows as typed tools.
//!
//! `mcp/` holds what refuses a caller (`refusal.rs`) and what a tool answers (`answer.rs`).
//! Enforces `AuthPolicy` and `rateLimit` when declared on `trigger.mcp` and returns structured
//! JSON-RPC errors. A tool's workflow gets the same `request` an http route does (headers too).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use blok_domain::{
    AuthMode, AuthPolicy, JsonSchema, McpServerConfig, McpTrigger, Principal, ToolAnnotations,
    Workflow, WorkflowShape, tool_input, tool_name,
};
use blok_engine::{CallOptions, Clock, Engine, SystemClock};
use blok_http::{
    Authenticator, HeaderValue, HttpRequest, RateLimiter, build_request_payload, check_fields,
    credential_of, header_credential, verify_credential,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

mod answer;
mod refusal;

use answer::{invalid_arguments, tool_result};
use refusal::Refusal;

/// The versions of the protocol it speaks, the newest first: an agent that asks for one of them
/// gets it, and any other gets the newest to decide.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// Metadata for a single exposed MCP tool derived from a `Workflow`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDef {
    pub name: String,
    pub workflow_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "ToolAnnotations::is_empty")]
    pub annotations: ToolAnnotations,
    /// The schema its arguments are checked against, when the workflow declares one.
    #[serde(skip)]
    pub body: Option<JsonSchema>,
    #[serde(skip)]
    pub auth: Option<AuthPolicy>,
    #[serde(skip)]
    pub rate_limit: Option<Arc<RateLimiter>>,
    #[serde(skip)]
    pub idempotent: bool,
    /// The named server that has it; another one may have a tool with the same name.
    #[serde(skip)]
    pub server: Option<String>,
}

/// Configuration for `McpServer`.
#[derive(Clone)]
pub struct McpConfig {
    pub server_name: String,
    pub server_version: String,
    pub authenticator: Option<Arc<dyn Authenticator>>,
    /// blok.json `mcp`, its `${env.*}` read.
    pub server: McpServerConfig,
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
            server: McpServerConfig::default(),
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
    /// One tool per workflow with `trigger.mcp` among `workflows` (the ones of this server); an error names a workflow whose `rateLimit` is invalid.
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
            let tool = tool_of(wf_id, wf, mcp, shapes.get(wf_id))?;
            tools.insert(tool.name.clone(), tool);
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
        let call = match self.receive(headers, client_ip).await {
            Ok(call) => call,
            Err(refused) => return Some(refused.rpc(&id_of(&envelope))),
        };
        self.answer(envelope, &call).await.map(|reply| match reply {
            Reply::Said(answer) => answer,
            Reply::Refused(id, refused) => refused.rpc(&id),
        })
    }

    /// The caller of one HTTP request, signed in as blok.json `mcp.auth` asks.
    async fn receive<'a>(
        &self,
        headers: &BTreeMap<String, HeaderValue>,
        client_ip: Option<&'a str>,
    ) -> Result<Caller<'a>, Refusal> {
        let request = HttpRequest {
            method: "POST".to_owned(),
            headers: headers.clone(),
            ..HttpRequest::default()
        };
        let principal = match &self.config.server.auth {
            Some(policy) => {
                let found = self.sign_in(policy, &request, client_ip).await?;
                admit(policy, found.as_ref(), "MCP server")?;
                found
            }
            None => None,
        };
        Ok(Caller {
            request,
            ip: client_ip,
            principal,
        })
    }

    async fn answer(&self, envelope: Value, caller: &Caller<'_>) -> Option<Reply> {
        let Value::Array(batch) = envelope else {
            return self.handle_one(envelope, caller).await;
        };
        let invalid = |why: &str| {
            let message = format!("Invalid JSON-RPC 2.0 request: {why}.");
            Some(Reply::Said(rpc_error(&Value::Null, -32600, &message)))
        };
        if batch.is_empty() {
            return invalid("the batch is empty");
        }
        // One HTTP request must not start an unbounded number of runs.
        if batch.len() > MAX_BATCH {
            return invalid(&format!("a batch holds at most {MAX_BATCH} messages"));
        }
        let mut answers = Vec::new();
        for message in batch {
            answers.extend(
                self.handle_one(message, caller)
                    .await
                    .map(|reply| match reply {
                        Reply::Said(answer) => answer,
                        // The other messages have answers: the status cannot speak for all.
                        Reply::Refused(id, refused) => refused.rpc(&id),
                    }),
            );
        }
        (!answers.is_empty()).then_some(Reply::Said(Value::Array(answers)))
    }

    async fn handle_one(&self, envelope: Value, caller: &Caller<'_>) -> Option<Reply> {
        if needs_no_answer(&envelope) {
            return None;
        }
        let Ok(req) = serde_json::from_value::<JsonRpcRequest>(envelope) else {
            let why = "Invalid JSON-RPC 2.0 request.";
            return Some(Reply::Said(rpc_error(&Value::Null, -32600, why)));
        };
        let result = match req.method.as_str() {
            "initialize" => self.introduction(&req.params),
            "ping" => json!({}),
            "tools/list" => {
                let tools: Vec<Value> = self.tools.values().map(listed).collect();
                json!({ "tools": tools })
            }
            "tools/call" => {
                let answered = self.handle_tool_call(&req.id, &req.params, caller).await;
                return Some(answered.map_or_else(|no| Reply::Refused(req.id, no), Reply::Said));
            }
            other => {
                let why = format!("Method \"{other}\" not found.");
                return Some(Reply::Said(rpc_error(&req.id, -32601, &why)));
            }
        };
        Some(Reply::Said(
            json!({ "jsonrpc": "2.0", "id": req.id, "result": result }),
        ))
    }

    /// What `initialize` answers: the protocol's version, and what the server says of itself.
    fn introduction(&self, params: &Value) -> Value {
        let asked = params["protocolVersion"].as_str();
        let version = PROTOCOL_VERSIONS
            .into_iter()
            .find(|known| Some(*known) == asked)
            .unwrap_or(PROTOCOL_VERSIONS[0]);
        let about = &self.config.server;
        let mut info = json!({
            "name": about.name.as_ref().unwrap_or(&self.config.server_name),
            "version": about.version.as_ref().unwrap_or(&self.config.server_version),
        });
        if let Some(title) = &about.title {
            info["title"] = json!(title);
        }
        let mut out = json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": info,
        });
        if let Some(instructions) = &about.instructions {
            out["instructions"] = json!(instructions);
        }
        out
    }

    async fn handle_tool_call(
        &self,
        id: &Value,
        params: &Value,
        caller: &Caller<'_>,
    ) -> Result<Value, Refusal> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            let why = "Missing required parameter \"name\".";
            return Ok(rpc_error(id, -32602, why));
        };
        let Some(tool) = self.tools.get(name) else {
            let why = format!("Unknown MCP tool \"{name}\".");
            return Ok(rpc_error(id, -32602, &why));
        };
        let principal = self.authorize_tool(tool, caller).await?;
        if let Some(limiter) = &tool.rate_limit
            && let Some(seconds) = limiter
                .admit(
                    &self.engine,
                    &tool.workflow_id,
                    (principal.as_ref(), caller.ip),
                    SystemClock.now_ms(),
                )
                .await
        {
            return Ok(rate_limited(id, seconds));
        }
        let arguments = params.get("arguments").filter(|sent| !sent.is_null());
        let mut body = arguments.cloned().unwrap_or_else(|| json!({}));
        if let Some(schema) = &tool.body {
            body = match check_fields(schema, body) {
                Ok(body) => body,
                Err(why) => return Ok(invalid_arguments(id, &why)),
            };
        }
        let request = HttpRequest {
            body,
            ..caller.request.clone()
        };
        if let Err(paused) = self.engine.refuse_paused(&tool.workflow_id).await {
            return Ok(tool_result(id, Err(paused), None));
        }
        let run_id = tool
            .idempotent
            .then(|| idempotent_run_id(tool, principal.as_ref(), &request));
        let opts = CallOptions {
            auth: principal,
            run_id: run_id.clone(),
            // The run's stored output answers the same call again.
            run_key: run_id.clone(),
            started_by: Some("mcp"),
            hears_error: true,
            ..CallOptions::default()
        };
        let outcome = self
            .engine
            .call_with_options(&tool.workflow_id, build_request_payload(&request), opts)
            .await;
        Ok(tool_result(id, outcome, run_id.as_deref()))
    }

    async fn authorize_tool(
        &self,
        tool: &McpToolDef,
        caller: &Caller<'_>,
    ) -> Result<Option<Principal>, Refusal> {
        let Some(policy) = tool.auth.as_ref().filter(|p| p.mode != AuthMode::Public) else {
            return Ok(None);
        };
        // The server already asked the same question of the same request.
        let same =
            |server: &&AuthPolicy| server.verify == policy.verify && server.header == policy.header;
        let principal = match self.config.server.auth.as_deref().filter(same) {
            Some(_) => caller.principal.clone(),
            None => self.sign_in(policy, &caller.request, caller.ip).await?,
        };
        admit(policy, principal.as_ref(), "MCP tool")?;
        Ok(principal)
    }

    /// Who sent the request, as `policy` tells; `None` for an anonymous caller.
    async fn sign_in(
        &self,
        policy: &AuthPolicy,
        req: &HttpRequest,
        client_ip: Option<&str>,
    ) -> Result<Option<Principal>, Refusal> {
        let mut principal = match &self.config.authenticator {
            Some(auth) if header_credential(policy, req).is_none() => auth.authenticate(req).await,
            _ => None,
        };
        if principal.is_none() {
            principal = verify_credential(policy, &self.engine, req, client_ip)
                .await
                .map_err(|why| Refusal::unverified(&why, policy))?;
        }
        if principal.is_none() && policy.mode == AuthMode::Required {
            let sent = credential_of(policy, req).is_some();
            return Err(Refusal::unauthenticated(policy, sent));
        }
        Ok(principal)
    }
}

/// One HTTP request to the server, before any of its messages is read.
struct Caller<'a> {
    request: HttpRequest,
    ip: Option<&'a str>,
    /// Whom blok.json `mcp.auth` found.
    principal: Option<Principal>,
}

/// What one message gets.
enum Reply {
    Said(Value),
    /// The caller may not do it: over HTTP the status says so too (the message's id, and why).
    Refused(Value, Refusal),
}

/// Whether `caller` has the roles and scopes `policy` asks of whoever signs in.
fn admit(policy: &AuthPolicy, caller: Option<&Principal>, what: &str) -> Result<(), Refusal> {
    match caller {
        Some(p) if !p.has_any_role(&policy.roles) => Err(Refusal::role(what)),
        Some(p) if !p.has_all_scopes(&policy.scopes) => Err(Refusal::scope(what, &policy.scopes)),
        _ => Ok(()),
    }
}

/// The tool a workflow is; an error names the workflow whose `rateLimit` is invalid.
fn tool_of(
    wf_id: &str,
    wf: &Workflow,
    mcp: &McpTrigger,
    shape: Option<&WorkflowShape>,
) -> Result<McpToolDef, String> {
    let route = wf.trigger.as_ref().and_then(|t| t.http.as_ref());
    let body = mcp.body.as_ref().or_else(|| route?.body.as_ref()).cloned();
    let rate_limit = mcp
        .rate_limit
        .as_ref()
        .map(RateLimiter::new)
        .transpose()
        .map_err(|why| format!("{wf_id}: {why}"))?
        .map(Arc::new);
    Ok(McpToolDef {
        name: tool_name(wf_id, wf),
        workflow_id: wf_id.to_owned(),
        title: mcp.title.clone(),
        description: mcp
            .description
            .clone()
            .or_else(|| wf.description.clone())
            .unwrap_or_else(|| wf.name.clone()),
        input_schema: tool_input(wf, shape),
        annotations: mcp.annotations.clone(),
        body,
        auth: mcp.auth.clone(),
        rate_limit,
        idempotent: mcp.idempotent,
        server: mcp.server.clone(),
    })
}

/// A tool as `tools/list` shows it.
fn listed(tool: &McpToolDef) -> Value {
    let mut out = json!({
        "name": tool.name,
        "description": tool.description,
        "inputSchema": tool.input_schema,
    });
    if let Some(title) = &tool.title {
        out["title"] = json!(title);
    }
    if !tool.annotations.is_empty() {
        out["annotations"] = json!(tool.annotations);
    }
    out
}

/// Most messages one JSON-RPC batch may hold.
const MAX_BATCH: usize = 32;

/// Mounts `McpServer` onto an `axum::Router` at `POST` its path (`/mcp`).
pub fn mcp_axum_router(server: Arc<McpServer>) -> Router {
    let path = server.config.server.path().to_owned();
    Router::new()
        .route(&path, post(handle_mcp_http))
        .with_state(server)
}

async fn handle_mcp_http(
    State(server): State<Arc<McpServer>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let header_map = crate::http_axum::build_headers_map(&headers);
    let ip = crate::http_axum::caller_addr(peer.as_ref(), &headers).map(blok_http::rate_limit_key);
    let refuse = |id: &Value, refused: &Refusal| {
        refused.response(id, &server.config.server, (&uri, &headers))
    };
    let caller = match server.receive(&header_map, ip.as_deref()).await {
        Ok(caller) => caller,
        Err(refused) => {
            let id = body.map_or(Value::Null, |Json(envelope)| id_of(&envelope));
            return refuse(&id, &refused);
        }
    };
    let envelope = match body {
        Ok(Json(envelope)) => envelope,
        Err(unread) => return unread.into_response(),
    };
    match server.answer(envelope, &caller).await {
        Some(Reply::Said(answer)) => Json(answer).into_response(),
        Some(Reply::Refused(id, refused)) => refuse(&id, &refused),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// The `id` of a message, null for a batch.
fn id_of(envelope: &Value) -> Value {
    envelope.get("id").cloned().unwrap_or_default()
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
    let name = match &tool.server {
        Some(server) => format!("{server}/{}", tool.name),
        None => tool.name.clone(),
    };
    let seed = json!([name, tenant, subject, key, request.body]);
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
