//! MCP (Model Context Protocol) JSON-RPC 2.0 adapter exposing Blok workflows as typed tools.
//!
//! Enforces `AuthPolicy` when declared on `trigger.mcp` and returns structured JSON-RPC errors.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use blok_domain::{AuthMode, AuthPolicy, Principal, Workflow, WorkflowShape, tool_name};
use blok_engine::{CallOptions, Engine};
use blok_http::{Authenticator, HeaderValue, HttpRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
    pub fn from_workflows(
        engine: Arc<Engine>,
        workflows: &[(String, Workflow)],
        shapes: &BTreeMap<String, WorkflowShape>,
        config: McpConfig,
    ) -> Self {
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
            tools.insert(
                name.clone(),
                McpToolDef {
                    name,
                    workflow_id: wf_id.clone(),
                    description,
                    input_schema,
                    auth: mcp.auth.clone(),
                },
            );
        }
        Self {
            engine,
            config,
            tools,
        }
    }

    pub fn tools(&self) -> Vec<&McpToolDef> {
        self.tools.values().collect()
    }

    /// Processes a single JSON-RPC 2.0 MCP envelope (`initialize`, `tools/list`, `tools/call`).
    pub async fn handle_rpc(
        &self,
        envelope: Value,
        headers: &BTreeMap<String, HeaderValue>,
    ) -> Value {
        let Ok(req) = serde_json::from_value::<JsonRpcRequest>(envelope) else {
            return rpc_error(&Value::Null, -32600, "Invalid JSON-RPC 2.0 request.");
        };
        match req.method.as_str() {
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
            "tools/call" => self.handle_tool_call(&req.id, &req.params, headers).await,
            other => rpc_error(&req.id, -32601, &format!("Method \"{other}\" not found.")),
        }
    }

    async fn handle_tool_call(
        &self,
        id: &Value,
        params: &Value,
        headers: &BTreeMap<String, HeaderValue>,
    ) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return rpc_error(id, -32602, "Missing required parameter \"name\".");
        };
        let Some(tool) = self.tools.get(name) else {
            return rpc_error(id, -32602, &format!("Unknown MCP tool \"{name}\"."));
        };
        let principal = match self.authorize_tool(tool, headers).await {
            Ok(p) => p,
            Err((code, msg)) => return rpc_error(id, code, &msg),
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let opts = CallOptions {
            auth: principal,
            ..CallOptions::default()
        };
        match self
            .engine
            .call_with_options(&tool.workflow_id, json!({ "body": args }), opts)
            .await
        {
            Ok(output) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": output.to_string() }],
                    "isError": false,
                }
            }),
            Err(err) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": json!({ "error": err.code, "message": err.message }).to_string() }],
                    "isError": true,
                }
            }),
        }
    }

    async fn authorize_tool(
        &self,
        tool: &McpToolDef,
        headers: &BTreeMap<String, HeaderValue>,
    ) -> Result<Option<Principal>, (i64, String)> {
        let Some(policy) = &tool.auth else {
            return Ok(None);
        };
        if policy.mode == AuthMode::Public {
            return Ok(None);
        }
        let req = HttpRequest {
            method: "POST".to_owned(),
            headers: headers.clone(),
            ..HttpRequest::default()
        };
        let principal = match &self.config.authenticator {
            Some(auth) => auth.authenticate(&req).await,
            None => None,
        };
        let Some(p) = principal else {
            return if policy.mode == AuthMode::Required {
                Err((-32001, "Authentication is required.".to_owned()))
            } else {
                Ok(None)
            };
        };
        if !policy.roles.is_empty() && !policy.roles.iter().any(|r| p.roles.contains(r)) {
            return Err((-32003, "Insufficient role for this MCP tool.".to_owned()));
        }
        if !policy.scopes.is_empty() && !policy.scopes.iter().all(|s| p.scopes.contains(s)) {
            return Err((-32003, "Insufficient scope for this MCP tool.".to_owned()));
        }
        Ok(Some(p))
    }
}

/// Mounts `McpServer` onto an `axum::Router` at `POST /mcp`.
pub fn mcp_axum_router(server: Arc<McpServer>) -> Router {
    Router::new()
        .route("/mcp", post(handle_mcp_http))
        .with_state(server)
}

async fn handle_mcp_http(
    State(server): State<Arc<McpServer>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut header_map = BTreeMap::new();
    for (k, v) in &headers {
        if let Ok(s) = v.to_str() {
            header_map.insert(
                k.as_str().to_ascii_lowercase(),
                HeaderValue::Single(s.to_owned()),
            );
        }
    }
    Json(server.handle_rpc(body, &header_map).await)
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
