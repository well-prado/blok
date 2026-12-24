//! Shared `ForeignKernelBuilder` and `ForeignKernel` used by both `blok-napi` and `blok-pyo3`.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, ErrorCategory, JsonSchema, NodeContract, Principal, ProjectRuntimeConfig,
    WasiComponentManifestV1, Workflow, WorkflowShape, next_run, parse_schedule,
};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, HostBinaryProbe, MemorySecretStore,
    NodeContext, NodeHandler, ResolvedConnections, RunJournal, RuntimeManager, SecretStore,
    SystemClock,
};
use blok_http::{AnswerOptions, HttpBinding, HttpRequest, answer, http_binding, openapi_document};
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use blok_triggers::SystemBinaryProbe;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::casing::{map_json_keys_to_camel, map_json_keys_to_snake};

/// Serializable error envelope exchanged across N-API / `PyO3` boundaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignErrorPayload {
    pub code: String,
    pub message: String,
    pub node: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

impl From<&BlokError> for ForeignErrorPayload {
    fn from(err: &BlokError) -> Self {
        Self {
            code: err.code.clone(),
            message: err.message.clone(),
            node: err.node.clone(),
            retryable: err.retryable,
            http_status: err.http_status,
        }
    }
}

/// Snapshot of step context handed to a foreign (JS/Python) node callback.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignCallContext {
    pub node_id: String,
    pub run_id: Option<String>,
    pub connections: ResolvedConnections,
}

/// Async callback signature bridging a JS (`napi`) or Python (`pyo3`) function into `blok-engine`.
pub type ForeignNodeCallback = Arc<
    dyn Fn(
            Value,
            ForeignCallContext,
        ) -> Pin<Box<dyn Future<Output = Result<Value, BlokError>> + Send>>
        + Send
        + Sync,
>;

/// `NodeHandler` wrapping a foreign-language host callback (TS or Python) with contract enforcement.
pub struct ForeignNodeHandler {
    contract: NodeContract,
    callback: ForeignNodeCallback,
    snake_case_bridge: bool,
}

impl std::fmt::Debug for ForeignNodeHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForeignNodeHandler")
            .field("id", &self.contract.id)
            .field("snake_case_bridge", &self.snake_case_bridge)
            .finish_non_exhaustive()
    }
}

impl ForeignNodeHandler {
    pub fn new(
        contract: NodeContract,
        callback: ForeignNodeCallback,
        snake_case_bridge: bool,
    ) -> Self {
        Self {
            contract,
            callback,
            snake_case_bridge,
        }
    }
}

#[async_trait]
impl NodeHandler for ForeignNodeHandler {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let forwarded_input = if self.snake_case_bridge {
            map_json_keys_to_snake(&input)
        } else {
            input
        };
        let foreign_ctx = ForeignCallContext {
            node_id: ctx.contract.id.clone(),
            run_id: ctx.run_id.clone(),
            connections: ctx.connections.clone(),
        };
        match (self.callback)(forwarded_input, foreign_ctx).await {
            Ok(out) => {
                if let Some(err_obj) = out.get("__blokError").and_then(Value::as_object) {
                    let code = err_obj
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("unexpected");
                    let msg = err_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Node failed.");
                    return Err(ctx.fail(code, msg));
                }
                if self.snake_case_bridge {
                    Ok(map_json_keys_to_camel(&out))
                } else {
                    Ok(out)
                }
            }
            Err(err) => {
                if err.category == ErrorCategory::Data && !self.contract.declares_error(&err.code) {
                    return Err(ctx.fail(&err.code, err.message));
                }
                Err(err)
            }
        }
    }
}

/// Optional call arguments passed as JSON from JS/Python hosts.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForeignCallOptions {
    run_id: Option<String>,
    idempotency_key: Option<String>,
    auth: Option<Principal>,
}

/// Builder configuring a `ForeignKernel` from JSON contracts, workflows, WASI artifacts, and callbacks.
pub struct ForeignKernelBuilder {
    nodes: Vec<Arc<dyn NodeHandler>>,
    workflows: Vec<(String, Workflow)>,
    built_requests: BTreeMap<String, JsonSchema>,
    env: BTreeMap<String, String>,
    secrets: MemorySecretStore,
    journal: Option<Arc<dyn RunJournal>>,
    wasm_host: Option<Arc<WasmHost>>,
    runtime_manager: RuntimeManager,
    project_runtimes: ProjectRuntimeConfig,
    binary_probe: Arc<dyn HostBinaryProbe>,
}

impl std::fmt::Debug for ForeignKernelBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForeignKernelBuilder")
            .field("nodes", &self.nodes.len())
            .field("workflows", &self.workflows.len())
            .finish_non_exhaustive()
    }
}

impl Default for ForeignKernelBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ForeignKernelBuilder {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            workflows: Vec::new(),
            built_requests: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: MemorySecretStore::new(),
            journal: None,
            wasm_host: None,
            runtime_manager: RuntimeManager::with_builtin_catalog(),
            project_runtimes: ProjectRuntimeConfig::default(),
            binary_probe: Arc::new(SystemBinaryProbe::new()),
        }
    }

    pub fn register_foreign_node(
        &mut self,
        contract_json: &str,
        callback: ForeignNodeCallback,
        snake_case_bridge: bool,
    ) -> Result<(), BlokError> {
        let contract: NodeContract = serde_json::from_str(contract_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid node contract JSON: {e}"), "ffi")
        })?;
        self.nodes.push(Arc::new(ForeignNodeHandler::new(
            contract,
            callback,
            snake_case_bridge,
        )));
        Ok(())
    }

    pub fn register_wasi_node(
        &mut self,
        contract_json: &str,
        manifest_json: &str,
        wasm_bytes: Vec<u8>,
    ) -> Result<(), BlokError> {
        let contract: NodeContract = serde_json::from_str(contract_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid WASI contract JSON: {e}"), "ffi")
        })?;
        let manifest: WasiComponentManifestV1 =
            serde_json::from_str(manifest_json).map_err(|e| {
                BlokError::invalid_input(format!("Invalid WASI manifest JSON: {e}"), "ffi")
            })?;
        let host = if let Some(existing) = &self.wasm_host {
            Arc::clone(existing)
        } else {
            let created = Arc::new(WasmHost::new(WasmHostConfig::default())?);
            self.wasm_host = Some(Arc::clone(&created));
            created
        };
        self.nodes.push(Arc::new(WasiNodeHandler::new(
            contract, manifest, wasm_bytes, host,
        )));
        Ok(())
    }

    pub fn register_workflow_json(
        &mut self,
        id: impl Into<String>,
        workflow_json: &str,
    ) -> Result<(), BlokError> {
        let wf: Workflow = serde_json::from_str(workflow_json)
            .map_err(|e| BlokError::invalid_input(format!("Invalid workflow JSON: {e}"), "ffi"))?;
        self.workflows.push((id.into(), wf));
        Ok(())
    }

    pub fn set_built_request_json(
        &mut self,
        workflow_id: impl Into<String>,
        schema_json: &str,
    ) -> Result<(), BlokError> {
        let schema: JsonSchema = serde_json::from_str(schema_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid built_request schema JSON: {e}"), "ffi")
        })?;
        self.built_requests.insert(workflow_id.into(), schema);
        Ok(())
    }

    pub fn set_env(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.env.insert(key.into(), value.into());
    }

    pub fn set_connection(&mut self, name: impl Into<String>, fields: BTreeMap<String, String>) {
        self.secrets.insert(name, fields);
    }

    pub fn enable_memory_journal(&mut self) {
        self.journal = Some(Arc::new(MemoryStore::new()));
    }

    pub async fn enable_sql_journal(&mut self, database_url: &str) -> Result<(), BlokError> {
        let store = SqlStore::connect(database_url).await?;
        self.journal = Some(Arc::new(store));
        Ok(())
    }

    pub fn set_project_runtimes_json(&mut self, config_json: &str) -> Result<(), BlokError> {
        self.project_runtimes = serde_json::from_str(config_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid project runtimes JSON: {e}"), "ffi")
        })?;
        Ok(())
    }

    pub fn set_binary_probe(&mut self, probe: Arc<dyn HostBinaryProbe>) {
        self.binary_probe = probe;
    }

    /// Validates runtime readiness and static workflow contracts, returning an immutable `ForeignKernel`.
    pub fn build(self) -> Result<ForeignKernel, BlokError> {
        self.runtime_manager
            .assert_project_ready(&self.project_runtimes, self.binary_probe.as_ref())?;

        let mut builder = EngineBuilder::new()
            .env(self.env.clone())
            .secrets(Arc::new(self.secrets) as Arc<dyn SecretStore>);
        for node in self.nodes {
            builder = builder.node(node);
        }
        for (id, wf) in &self.workflows {
            builder = builder.workflow(id.clone(), wf.clone());
        }
        for (id, req_schema) in self.built_requests {
            builder = builder.built_request(id, req_schema);
        }
        if let Some(journal) = self.journal {
            builder = builder.journal(journal);
        }

        let (engine, shapes) = builder.build().map_err(|problems| {
            BlokError::new(
                "workflow_check_failed",
                problems.join("\n"),
                "ffi",
                ErrorCategory::Configuration,
            )
        })?;

        let mut http_bindings = BTreeMap::new();
        let by_id: BTreeMap<_, _> = (self.workflows.iter())
            .map(|(id, wf)| (id.as_str(), wf))
            .collect();
        for (id, wf) in &self.workflows {
            if let Some(binding) = http_binding(id, wf, &self.env).map_err(|msg| {
                BlokError::new(
                    "invalid_http_binding",
                    msg,
                    id,
                    ErrorCategory::Configuration,
                )
            })? {
                http_bindings.insert(id.clone(), binding.reading_for(&by_id));
            }
        }

        Ok(ForeignKernel {
            engine: Arc::new(engine),
            workflows: self.workflows,
            shapes,
            http_bindings,
            runtime_manager: self.runtime_manager,
            binary_probe: self.binary_probe,
            clock: Arc::new(SystemClock),
        })
    }
}

/// Immutable, thread-safe foreign-language Blok kernel backed by the Rust `Engine`.
pub struct ForeignKernel {
    engine: Arc<Engine>,
    workflows: Vec<(String, Workflow)>,
    shapes: BTreeMap<String, WorkflowShape>,
    http_bindings: BTreeMap<String, HttpBinding>,
    runtime_manager: RuntimeManager,
    binary_probe: Arc<dyn HostBinaryProbe>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ForeignKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForeignKernel")
            .field("workflows", &self.workflows.len())
            .field("http_bindings", &self.http_bindings.len())
            .finish_non_exhaustive()
    }
}

impl ForeignKernel {
    /// Invokes any node or workflow using JSON input/output strings.
    pub async fn call_json(
        &self,
        id: &str,
        input_json: &str,
        options_json: Option<&str>,
    ) -> Result<String, BlokError> {
        let input: Value = serde_json::from_str(input_json)
            .map_err(|e| BlokError::invalid_input(format!("Invalid input JSON: {e}"), id))?;
        let opts = match options_json {
            None | Some("") => CallOptions::default(),
            Some(raw) => {
                let parsed: ForeignCallOptions = serde_json::from_str(raw).map_err(|e| {
                    BlokError::invalid_input(format!("Invalid call options JSON: {e}"), id)
                })?;
                CallOptions {
                    run_id: parsed.run_id,
                    idempotency_key: parsed.idempotency_key,
                    auth: parsed.auth,
                    ..CallOptions::default()
                }
            }
        };
        let out = self.engine.call_with_options(id, input, opts).await?;
        serde_json::to_string(&out).map_err(|e| BlokError::unexpected(e.to_string(), id))
    }

    /// Resumes a durable run by id.
    pub async fn resume_run_json(&self, run_id: &str) -> Result<String, BlokError> {
        let out = self.engine.resume_run(run_id).await?;
        serde_json::to_string(&out).map_err(|e| BlokError::unexpected(e.to_string(), "ffi"))
    }

    /// Runs a single HTTP route through `blok_http::answer` (powers thin Fastify/Hono/Express/FastAPI adapters).
    pub async fn answer_http_json(
        &self,
        workflow_id: &str,
        request_json: &str,
        raw_body: Option<Vec<u8>>,
    ) -> Result<String, BlokError> {
        self.answer_http_at_json(workflow_id, request_json, raw_body, None)
            .await
    }

    /// Runs a single HTTP route with an optional deterministic `now_ms` clock override (for HMAC tests).
    pub async fn answer_http_at_json(
        &self,
        workflow_id: &str,
        request_json: &str,
        raw_body: Option<Vec<u8>>,
        now_ms: Option<u64>,
    ) -> Result<String, BlokError> {
        let Some(binding) = self.http_bindings.get(workflow_id) else {
            return Err(BlokError::new(
                "http_binding_not_found",
                format!("Workflow \"{workflow_id}\" does not expose an HTTP trigger."),
                workflow_id,
                ErrorCategory::NotFound,
            ));
        };
        let req: HttpRequest = serde_json::from_str(request_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid HTTP request JSON: {e}"), workflow_id)
        })?;
        let clock: Arc<dyn Clock> = match now_ms {
            Some(ms) => Arc::new(FixedClock::new(ms)),
            None => Arc::clone(&self.clock),
        };
        let opts = AnswerOptions {
            raw: raw_body,
            clock,
            ..AnswerOptions::default()
        };
        let ans = answer(binding, &self.engine, &req, &opts).await;
        serde_json::to_string(&json!({ "status": ans.status, "body": ans.body }))
            .map_err(|e| BlokError::unexpected(e.to_string(), workflow_id))
    }

    /// Generates an `OpenAPI` 3.1 JSON string for all registered HTTP workflows.
    pub fn openapi_json(&self, title: &str, version: &str) -> String {
        let doc = openapi_document(title, version, &self.workflows, &self.shapes);
        serde_json::to_string(&doc).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Discovers which pluggable language runtimes are available on the current host machine.
    pub fn discover_host_runtimes_json(&self) -> String {
        let reports = self
            .runtime_manager
            .discover_host_runtimes(self.binary_probe.as_ref());
        serde_json::to_string(&reports).unwrap_or_else(|_| "[]".to_owned())
    }

    /// Validates a `ProjectRuntimeConfig` JSON against this host machine and returns the full report.
    pub fn check_project_runtimes_json(&self, config_json: &str) -> Result<String, BlokError> {
        let cfg: ProjectRuntimeConfig = serde_json::from_str(config_json).map_err(|e| {
            BlokError::invalid_input(format!("Invalid project runtimes JSON: {e}"), "ffi")
        })?;
        let report = self
            .runtime_manager
            .check_project_readiness(&cfg, self.binary_probe.as_ref());
        serde_json::to_string(&report).map_err(|e| BlokError::unexpected(e.to_string(), "ffi"))
    }
}

/// Evaluates the next cron run after `after_iso` in `timezone`, returning an RFC 3339 UTC timestamp.
pub fn next_schedule_run_iso(
    schedule_expr: &str,
    after_iso: &str,
    timezone: &str,
) -> Result<String, BlokError> {
    let sched = parse_schedule(schedule_expr)
        .map_err(|e| BlokError::invalid_input(e.to_string(), "schedule"))?;
    let after = chrono::DateTime::parse_from_rfc3339(after_iso)
        .map_err(|e| BlokError::invalid_input(e.to_string(), "schedule"))?
        .with_timezone(&chrono::Utc);
    let next = next_run(&sched, after, timezone)
        .map_err(|e| BlokError::invalid_input(e.to_string(), "schedule"))?;
    Ok(next.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}
