//! Composition Root uniting `Engine`, `RuntimeManager`, HTTP, `OpenAPI`, MCP, and Studio API.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::routing::get;
use axum::{Json, Router};
use blok_domain::{
    BlokError, ErrorCategory, NodeContract, ProjectRuntimeConfig, Workflow, WorkflowShape,
};
use blok_engine::{
    Clock, Engine, HostBinaryProbe, Logger, NoopLogger, RunJournal, RuntimeManager,
    StudioMetadataStore, SystemClock, TraceStore,
};
use blok_http::{
    Authenticator, HttpBinding, http_binding, openapi_document, validate_auth_bindings,
};
use blok_triggers::{
    AxumHttpConfig, McpConfig, McpServer, SystemBinaryProbe, build_http_router, mcp_axum_router,
    openapi_router,
};
use serde_json::{Value, json};

use crate::metrics::{PrometheusMetricsRegistry, metrics_router};
use crate::studio_api::{StudioState, studio_router};

/// High-level metadata for a `BlokServer` instance.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct ServerConfig {
    pub title: String,
    pub version: String,
    pub enable_studio: bool,
    pub studio_require_auth: bool,
    pub enable_mcp: bool,
    pub enforce_runtime_readiness: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            title: "Blok Server".to_owned(),
            version: "3.0.0".to_owned(),
            enable_studio: true,
            studio_require_auth: false,
            enable_mcp: true,
            enforce_runtime_readiness: true,
        }
    }
}

/// Assembled server holding the Axum `Router` and `OpenAPI` document.
pub struct BlokServer {
    router: Router,
    openapi: Value,
    bindings_count: usize,
    mcp_tools_count: usize,
}

impl std::fmt::Debug for BlokServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokServer")
            .field("bindings_count", &self.bindings_count)
            .field("mcp_tools_count", &self.mcp_tools_count)
            .finish_non_exhaustive()
    }
}

impl BlokServer {
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    pub fn into_router(self) -> Router {
        self.router
    }

    pub fn openapi(&self) -> &Value {
        &self.openapi
    }
}

/// Explicit Dependency-Injection builder for `BlokServer`.
pub struct BlokServerBuilder {
    config: ServerConfig,
    engine: Arc<Engine>,
    workflows: Vec<(String, Workflow)>,
    contracts: Vec<NodeContract>,
    shapes: BTreeMap<String, WorkflowShape>,
    studio_dist_dir: Option<PathBuf>,
    env: BTreeMap<String, String>,
    authenticator: Option<Arc<dyn Authenticator>>,
    clock: Arc<dyn Clock>,
    log: Arc<dyn Logger>,
    trace_store: Option<Arc<dyn TraceStore>>,
    metadata_store: Option<Arc<dyn StudioMetadataStore>>,
    journal: Option<Arc<dyn RunJournal>>,
    metrics_registry: Option<Arc<PrometheusMetricsRegistry>>,
    runtime_manager: Arc<RuntimeManager>,
    project_runtimes: ProjectRuntimeConfig,
    binary_probe: Arc<dyn HostBinaryProbe>,
}

impl std::fmt::Debug for BlokServerBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokServerBuilder")
            .field("config", &self.config)
            .field("workflows", &self.workflows.len())
            .finish_non_exhaustive()
    }
}

impl BlokServerBuilder {
    pub fn new(
        engine: Arc<Engine>,
        workflows: Vec<(String, Workflow)>,
        shapes: BTreeMap<String, WorkflowShape>,
    ) -> Self {
        Self {
            config: ServerConfig::default(),
            engine,
            workflows,
            contracts: Vec::new(),
            shapes,
            studio_dist_dir: None,
            env: BTreeMap::new(),
            authenticator: None,
            clock: Arc::new(SystemClock),
            log: Arc::new(NoopLogger),
            trace_store: None,
            metadata_store: None,
            journal: None,
            metrics_registry: None,
            runtime_manager: Arc::new(RuntimeManager::with_builtin_catalog()),
            project_runtimes: ProjectRuntimeConfig::default(),
            binary_probe: Arc::new(SystemBinaryProbe::new()),
        }
    }

    pub fn config(mut self, config: ServerConfig) -> Self {
        self.config = config;
        self
    }

    pub fn contracts(mut self, contracts: Vec<NodeContract>) -> Self {
        self.contracts = contracts;
        self
    }

    pub fn studio_dist_dir(mut self, dir: PathBuf) -> Self {
        self.studio_dist_dir = Some(dir);
        self
    }

    pub fn env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    pub fn authenticator(mut self, auth: Arc<dyn Authenticator>) -> Self {
        self.authenticator = Some(auth);
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn logger(mut self, log: Arc<dyn Logger>) -> Self {
        self.log = log;
        self
    }

    pub fn trace_store(mut self, store: Arc<dyn TraceStore>) -> Self {
        self.trace_store = Some(store);
        self
    }

    pub fn metadata_store(mut self, store: Arc<dyn StudioMetadataStore>) -> Self {
        self.metadata_store = Some(store);
        self
    }

    pub fn journal(mut self, journal: Arc<dyn RunJournal>) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Opt-in: exposes `GET /metrics` in Prometheus text format `0.0.4`.
    pub fn metrics_registry(mut self, registry: Arc<PrometheusMetricsRegistry>) -> Self {
        self.metrics_registry = Some(registry);
        self
    }

    pub fn runtime_manager(mut self, manager: Arc<RuntimeManager>) -> Self {
        self.runtime_manager = manager;
        self
    }

    pub fn project_runtimes(mut self, runtimes: ProjectRuntimeConfig) -> Self {
        self.project_runtimes = runtimes;
        self
    }

    pub fn binary_probe(mut self, probe: Arc<dyn HostBinaryProbe>) -> Self {
        self.binary_probe = probe;
        self
    }

    /// Validates runtime readiness, fail-closed auth bindings, and builds the complete Axum router.
    pub fn build(self) -> Result<BlokServer, BlokError> {
        if self.config.enforce_runtime_readiness {
            self.runtime_manager
                .assert_project_ready(&self.project_runtimes, self.binary_probe.as_ref())?;
        }
        let bindings = self.resolve_http_bindings()?;
        let openapi = openapi_document(
            &self.config.title,
            &self.config.version,
            &self.workflows,
            &self.shapes,
        );
        let bindings_count = bindings.len();
        let wf_count = self.workflows.len();

        let mut router = Router::new()
            .route(
                "/health",
                get(move || async move { Json(json!({ "status": "ok", "workflows": wf_count })) }),
            )
            .merge(build_http_router(
                bindings,
                &self.engine,
                &AxumHttpConfig {
                    authenticator: self.authenticator.clone(),
                    clock: Arc::clone(&self.clock),
                    log: Arc::clone(&self.log),
                },
            ))
            .merge(openapi_router(openapi.clone()));

        let mcp_tools_count = if self.config.enable_mcp {
            let (mcp_router, count) = self.build_mcp_router()?;
            router = router.merge(mcp_router);
            count
        } else {
            0
        };

        if let Some(metrics_reg) = self.metrics_registry.clone() {
            router = router.merge(metrics_router(metrics_reg));
        }

        if self.config.enable_studio {
            if self.config.studio_require_auth && self.authenticator.is_none() {
                return Err(BlokError::new(
                    "missing_authenticator",
                    "Studio is enabled with studio_require_auth=true, but no Authenticator (BLOK_JWT_SECRET) is configured.",
                    "server",
                    ErrorCategory::Configuration,
                ));
            }
            router = router.merge(studio_router(self.into_studio_state()));
        }

        Ok(BlokServer {
            router,
            openapi,
            bindings_count,
            mcp_tools_count,
        })
    }

    fn resolve_http_bindings(&self) -> Result<Vec<HttpBinding>, BlokError> {
        let mut bindings = Vec::new();
        let mut seen = BTreeSet::new();
        for (wf_id, wf) in &self.workflows {
            if let Some(binding) = http_binding(wf_id, wf, &self.env).map_err(|msg| {
                BlokError::new(
                    "invalid_http_binding",
                    msg,
                    wf_id,
                    ErrorCategory::Configuration,
                )
            })? {
                if is_reserved_path(&binding.path) {
                    return Err(BlokError::new(
                        "reserved_http_path",
                        format!(
                            "Workflow \"{wf_id}\" cannot bind reserved path \"{}\".",
                            binding.path
                        ),
                        wf_id,
                        ErrorCategory::Configuration,
                    ));
                }
                if !seen.insert((format!("{:?}", binding.method), binding.path.clone())) {
                    return Err(BlokError::new(
                        "duplicate_http_route",
                        format!(
                            "Duplicate HTTP route {:?} \"{}\" declared by workflow \"{wf_id}\".",
                            binding.method, binding.path
                        ),
                        wf_id,
                        ErrorCategory::Configuration,
                    ));
                }
                bindings.push(binding);
            }
        }
        validate_auth_bindings(&bindings, self.authenticator.as_ref()).map_err(|msg| {
            BlokError::new(
                "missing_authenticator",
                msg,
                "server",
                ErrorCategory::Configuration,
            )
        })?;
        Ok(bindings)
    }

    fn build_mcp_router(&self) -> Result<(Router, usize), BlokError> {
        if self.authenticator.is_none() {
            for (wf_id, wf) in &self.workflows {
                let requires = wf
                    .trigger
                    .as_ref()
                    .and_then(|t| t.mcp.as_ref())
                    .and_then(|m| m.auth.as_ref())
                    .is_some_and(|a| a.mode == blok_domain::AuthMode::Required);
                if requires {
                    return Err(BlokError::new(
                        "missing_authenticator",
                        format!(
                            "MCP workflow \"{wf_id}\" requires auth, but no Authenticator is configured."
                        ),
                        wf_id,
                        ErrorCategory::Configuration,
                    ));
                }
            }
        }
        let mcp = Arc::new(McpServer::from_workflows(
            Arc::clone(&self.engine),
            &self.workflows,
            &self.shapes,
            McpConfig {
                server_name: self.config.title.clone(),
                server_version: self.config.version.clone(),
                authenticator: self.authenticator.clone(),
            },
        ));
        let count = mcp.tools().len();
        Ok((mcp_axum_router(mcp), count))
    }

    fn into_studio_state(self) -> StudioState {
        StudioState {
            engine: self.engine,
            workflows: Arc::new(self.workflows),
            contracts: Arc::new(self.contracts),
            studio_dist_dir: self.studio_dist_dir,
            clock: self.clock,
            trace_store: self.trace_store,
            metadata_store: self.metadata_store,
            journal: self.journal,
            runtime_manager: self.runtime_manager,
            project_runtimes: Arc::new(self.project_runtimes),
            binary_probe: self.binary_probe,
            cached_runtimes: Arc::new(OnceLock::new()),
            authenticator: self.authenticator,
            require_auth: self.config.studio_require_auth,
        }
    }
}

fn is_reserved_path(path: &str) -> bool {
    matches!(path, "/health" | "/openapi.json" | "/mcp" | "/metrics")
        || path == "/__blok"
        || path.starts_with("/__blok/")
}
