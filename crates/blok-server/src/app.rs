//! Composition Root uniting `Engine`, `RuntimeManager`, HTTP, `OpenAPI`, MCP, and Studio API.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blok_domain::{
    AuthMode, BlokError, ErrorCategory, McpServerConfig, NodeContract, ProjectRuntimeConfig,
    Workflow, WorkflowShape,
};
use blok_engine::studio_access::StudioAccess;
use blok_engine::studio_asks::StudioAsks;
use blok_engine::{
    Clock, DispatchStore, Engine, HostBinaryProbe, Logger, NoopLogger, RunJournal, RuntimeManager,
    StudioMetadataStore, SystemClock, TraceStore,
};
use blok_http::{
    Authenticator, HttpBinding, IdempotencyKeys, http_binding, openapi_document,
    validate_auth_bindings, validate_idempotency_bindings,
};
use blok_triggers::{
    AxumHttpConfig, McpConfig, McpServer, RouteProblem, SystemBinaryProbe, build_http_router,
    check_routes, count_unrouted, mcp_axum_router,
};
use serde_json::json;

use crate::local_only;
use crate::metrics::{PrometheusMetricsRegistry, metrics_router};
use crate::operator::{self, OperatorGuard, Secret};
use crate::realtime::{
    Beat, ChannelRules, RealtimeHub, RealtimeRouterConfig, SocketIo, SocketIoConfig,
    realtime_router, socketio_router,
};
use crate::studio_api::apart::{Apart, AskDesk};
use crate::studio_api::dashboards::Dashboards;
use crate::studio_api::fleet::Fleet;
use crate::studio_api::screens::Screens;
use crate::studio_api::static_ui::{page_errors, serve_public_spa};
use crate::studio_api::v1::connections::ConnectionsPanel;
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
    /// The server behind `POST /mcp` (blok.json `mcp`), its `${env.*}` read.
    pub mcp: McpServerConfig,
    pub enable_realtime: bool,
    pub realtime_require_auth: bool,
    /// The node that decides who may use the channels of a prefix (blok.json `realtime.authorize`).
    pub realtime_authorize: BTreeMap<String, String>,
    /// The Socket.IO endpoint (blok.json `realtime.socketio`); its nodes let clients in, so it is
    /// served even where `enable_realtime` is off.
    pub realtime_socketio: Option<SocketIoConfig>,
    pub enforce_runtime_readiness: bool,
    /// Production: `/metrics` and `/openapi.json` answer only an operator (see `operator.rs`).
    pub operator_endpoints_require_auth: bool,
    /// Keep `/openapi.json` public even when operator endpoints require auth (a public API's docs).
    pub public_openapi: bool,
    /// Bearer a Prometheus scraper sends for `/metrics` (`BLOK_METRICS_TOKEN`).
    pub metrics_token: Option<Secret>,
    /// Bearer an outside service (or its collector) sends to post OTLP spans to `/v1/traces`
    /// (`BLOK_OTLP_INGEST_TOKEN`, CLOUD-15); a `blok:studio` token is taken too.
    pub otlp_ingest_token: Option<Secret>,
    /// Production: `nosniff`, `SAMEORIGIN`, referrer policy and HSTS on responses that set none, and
    /// the strict rule for which `public/` files are kept for a year.
    pub security_headers: bool,
    /// Behind an edge (`BLOK_ORIGIN_SECRET`): only requests with the edge's secret header pass.
    pub origin_secret: Option<Secret>,
    /// The secret the edge is about to send instead (`BLOK_ORIGIN_SECRET_NEXT`), taken as well while
    /// `origin_secret` is rotated. Alone it locks nothing.
    pub origin_secret_next: Option<Secret>,
    /// The deploy this process is (`BLOK_DEPLOY_ID`, set by the platform): every response names it in
    /// `x-blok-deploy`, so an edge does not have to guess which one answered.
    pub deploy_id: Option<String>,
    /// `blokctl dev`: cookies drop `Secure`, which a browser that does not count
    /// `http://localhost` as secure (Safari) would refuse, losing the session and flash.
    pub plain_http_cookies: bool,
    /// Deployment protection (`BLOK_PROTECTED_HOSTS` + `BLOK_PROTECTION_SECRET`, see `protection.rs`).
    pub protection: Option<crate::protection::Protection>,
    /// Without `studio_require_auth`, `/__blok` answers only this machine's names and pages, and
    /// these (`BLOK_DEV_ALLOWED_HOSTS`, see `local_only.rs`).
    pub dev_allowed_hosts: local_only::AllowedHosts,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            title: "Blok Server".to_owned(),
            version: "3.0.0".to_owned(),
            enable_studio: true,
            studio_require_auth: false,
            enable_mcp: true,
            mcp: McpServerConfig::default(),
            enable_realtime: true,
            realtime_require_auth: false,
            realtime_authorize: BTreeMap::new(),
            realtime_socketio: None,
            enforce_runtime_readiness: true,
            operator_endpoints_require_auth: false,
            public_openapi: false,
            metrics_token: None,
            otlp_ingest_token: None,
            security_headers: false,
            origin_secret: None,
            origin_secret_next: None,
            deploy_id: None,
            plain_http_cookies: false,
            protection: None,
            dev_allowed_hosts: local_only::AllowedHosts::default(),
        }
    }
}

impl ServerConfig {
    /// The secrets the origin lock takes: none without `origin_secret`, else it and the next one.
    fn origin_secrets(&self) -> Vec<Secret> {
        let filled = |s: &Option<Secret>| s.clone().filter(|s| !s.0.is_empty());
        let Some(current) = filled(&self.origin_secret) else {
            return Vec::new();
        };
        std::iter::once(current)
            .chain(filled(&self.origin_secret_next))
            .collect()
    }
}

/// Assembled server holding the Axum `Router` and realtime hub.
pub struct BlokServer {
    router: Router,
    realtime_hub: Arc<RealtimeHub>,
    bindings_count: usize,
    mcp_tools_count: usize,
    mcp_paths: Vec<String>,
    desk: Option<Arc<AskDesk>>,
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

    /// Returns the server's live WebSocket/SSE presence and pub/sub hub.
    pub fn realtime_hub(&self) -> &Arc<RealtimeHub> {
        &self.realtime_hub
    }

    /// Where MCP answers: `/mcp` and the paths of blok.json `mcp.servers`, each when it has a tool
    /// or its `enabled` says so.
    pub fn mcp_paths(&self) -> &[String] {
        &self.mcp_paths
    }

    /// Answers what a Studio in a process of its own asks, with [`BlokServerBuilder::studio_asks`].
    pub fn ask_desk(&self) -> Option<&Arc<AskDesk>> {
        self.desk.as_ref()
    }
}

/// Explicit Dependency-Injection builder for `BlokServer`.
pub struct BlokServerBuilder {
    config: ServerConfig,
    engine: Arc<Engine>,
    workflows: Arc<Vec<(String, Workflow)>>,
    contracts: Arc<Vec<NodeContract>>,
    shapes: Arc<BTreeMap<String, WorkflowShape>>,
    screens: Screens,
    dashboards: Option<Dashboards>,
    workflow_sources: Arc<crate::studio_api::WorkflowSources>,
    shelf: Option<Arc<dyn crate::studio_api::shelf::Shelf>>,
    tables: Option<Arc<dyn blok_engine::table_look::TableLook>>,
    files: Option<Arc<dyn crate::studio_api::files::ProjectFiles>>,
    publisher: Option<Arc<dyn crate::studio_api::publish::Publisher>>,
    history: Option<Arc<dyn crate::studio_api::history::History>>,
    releases: Option<Arc<blok_engine::releases::Releases>>,
    tests: Option<Arc<dyn crate::studio_api::tests::ProjectTests>>,
    plans: Option<Arc<dyn crate::studio_api::plans::ProjectPlans>>,
    assistant: Option<Arc<dyn crate::studio_api::ask::Assistant>>,
    app_name: Option<String>,
    settings: Option<Arc<dyn crate::studio_api::settings::ProjectSettings>>,
    public_dir: Option<PathBuf>,
    cors_origins: Vec<String>,
    env: BTreeMap<String, String>,
    authenticator: Option<Arc<dyn Authenticator>>,
    clock: Arc<dyn Clock>,
    log: Arc<dyn Logger>,
    log_refusals: bool,
    trace_store: Option<Arc<dyn TraceStore>>,
    metadata_store: Option<Arc<dyn StudioMetadataStore>>,
    journal: Option<Arc<dyn RunJournal>>,
    dispatch_store: Option<Arc<dyn DispatchStore>>,
    streams: Option<crate::studio_api::v1::streams::Streams>,
    http_idempotency: Option<Arc<dyn IdempotencyKeys>>,
    inertia: Option<Arc<blok_http::Inertia>>,
    limits: Option<Arc<blok_http::NamedLimits>>,
    metrics_registry: Option<Arc<PrometheusMetricsRegistry>>,
    realtime_hub: Arc<RealtimeHub>,
    runtime_manager: Arc<RuntimeManager>,
    project_runtimes: ProjectRuntimeConfig,
    binary_probe: Arc<dyn HostBinaryProbe>,
    edge: Option<Arc<dyn crate::studio_api::edge::EdgeStatus>>,
    access: Option<Arc<dyn StudioAccess>>,
    asks: Option<(Arc<dyn StudioAsks>, Arc<dyn StudioAccess>)>,
    apart: Option<Arc<Apart>>,
    fleet: Option<Arc<Fleet>>,
    tickets_from: Option<Arc<str>>,
    observability: crate::studio_api::observability::Backends,
    connections: Option<Arc<dyn ConnectionsPanel>>,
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
    /// `workflows` and `shapes` as owned values or shared (`blokctl dev` shares them across
    /// reloads).
    pub fn new(
        engine: Arc<Engine>,
        workflows: impl Into<Arc<Vec<(String, Workflow)>>>,
        shapes: impl Into<Arc<BTreeMap<String, WorkflowShape>>>,
    ) -> Self {
        Self {
            config: ServerConfig::default(),
            engine,
            workflows: workflows.into(),
            contracts: Arc::default(),
            shapes: shapes.into(),
            screens: Screens::default(),
            dashboards: None,
            workflow_sources: Arc::default(),
            shelf: None,
            tables: None,
            files: None,
            publisher: None,
            history: None,
            releases: None,
            tests: None,
            plans: None,
            assistant: None,
            app_name: None,
            settings: None,
            public_dir: None,
            cors_origins: Vec::new(),
            env: BTreeMap::new(),
            authenticator: None,
            clock: Arc::new(SystemClock),
            log: Arc::new(NoopLogger),
            log_refusals: false,
            trace_store: None,
            metadata_store: None,
            journal: None,
            dispatch_store: None,
            streams: None,
            http_idempotency: None,
            inertia: None,
            limits: None,
            metrics_registry: None,
            realtime_hub: Arc::new(RealtimeHub::new()),
            runtime_manager: Arc::new(RuntimeManager::with_builtin_catalog()),
            project_runtimes: ProjectRuntimeConfig::default(),
            binary_probe: Arc::new(SystemBinaryProbe::new()),
            edge: None,
            access: None,
            asks: None,
            apart: None,
            fleet: None,
            tickets_from: None,
            observability: crate::studio_api::observability::Backends::default(),
            connections: None,
        }
    }

    pub fn config(mut self, config: ServerConfig) -> Self {
        self.config = config;
        self
    }

    pub fn contracts(mut self, contracts: impl Into<Arc<Vec<NodeContract>>>) -> Self {
        self.contracts = contracts.into();
        self
    }

    /// The edge in front of the app, shown by Studio's edge panel (`/__blok/api/edge`).
    pub fn edge_status(mut self, edge: Arc<dyn crate::studio_api::edge::EdgeStatus>) -> Self {
        self.edge = Some(edge);
        self
    }

    /// Studio's keys and the record of what they did, for a Studio that asks for a sign-in.
    pub fn studio_access(mut self, access: Arc<dyn StudioAccess>) -> Self {
        self.access = Some(access);
        self
    }

    /// Lets the app answer a Studio in a process of its own (BLOK-453), through the database and
    /// the record of who did what: it gives the app no route.
    #[must_use]
    pub fn studio_asks(mut self, asks: Arc<dyn StudioAsks>, record: Arc<dyn StudioAccess>) -> Self {
        self.asks = Some((asks, record));
        self
    }

    /// The app's processes, for the numbers and lines each of them keeps.
    pub fn fleet(mut self, fleet: Fleet) -> Self {
        self.fleet = Some(Arc::new(fleet));
        self
    }

    /// The app's connections: Studio's Connections screen, and, when blok.json declares accounts,
    /// the address a provider sends a person back to.
    pub fn connections(mut self, panel: Arc<dyn ConnectionsPanel>) -> Self {
        self.connections = Some(panel);
        self
    }

    /// The stores behind Studio's metrics, logs and alerts API (`blokctl obs add ..
    /// --backend blok`); a missing one answers 404.
    pub fn observability(mut self, backends: crate::studio_api::observability::Backends) -> Self {
        self.observability = backends;
        self
    }

    /// Studio's own pages: the ones packed in the binary, or a build in a folder.
    pub fn studio_screens(mut self, screens: Screens) -> Self {
        self.screens = screens;
        self
    }

    /// The app's `dashboards/` folder, which Studio reads at `/__blok/api/dashboards` (CLOUD-12).
    pub fn dashboards_dir(mut self, dir: PathBuf) -> Self {
        self.dashboards = Some(Dashboards::Folder(dir));
        self
    }

    /// The app's dashboards by name, where there is no folder to read them from.
    #[must_use]
    pub fn dashboards(mut self, texts: BTreeMap<String, String>) -> Self {
        self.dashboards = Some(Dashboards::Kept(Arc::new(texts)));
        self
    }

    /// The file each workflow was read from, by workflow id, for Studio's map.
    #[must_use]
    pub fn workflow_sources(mut self, sources: crate::studio_api::WorkflowSources) -> Self {
        self.workflow_sources = Arc::new(sources);
        self
    }

    /// What the project knows of its nodes and could add, for Studio's catalog of blocks.
    #[must_use]
    pub fn shelf(mut self, nodes: Arc<dyn crate::studio_api::shelf::Shelf>) -> Self {
        self.shelf = Some(nodes);
        self
    }

    /// The app's own tables, for Studio's Tables screen.
    #[must_use]
    pub fn tables(mut self, tables: Arc<dyn blok_engine::table_look::TableLook>) -> Self {
        self.tables = Some(tables);
        self
    }

    /// The versions of the workflows, where the project's folder is.
    #[must_use]
    pub fn history(mut self, history: Arc<dyn crate::studio_api::history::History>) -> Self {
        self.history = Some(history);
        self
    }

    /// The releases of a published project, which are its workflows' versions too.
    #[must_use]
    pub fn releases(mut self, releases: Arc<blok_engine::releases::Releases>) -> Self {
        self.history = Some(Arc::clone(&releases) as _);
        self.releases = Some(releases);
        self
    }

    /// The project's workflow files, for Studio to edit.
    #[must_use]
    pub fn files(mut self, files: Arc<dyn crate::studio_api::files::ProjectFiles>) -> Self {
        self.files = Some(files);
        self
    }

    /// The way of what Studio saved to the branch that is deployed.
    #[must_use]
    pub fn publisher(mut self, way: Arc<dyn crate::studio_api::publish::Publisher>) -> Self {
        self.publisher = Some(way);
        self
    }

    /// What the project is set to, for Studio.
    #[must_use]
    pub fn settings(
        mut self,
        settings: Arc<dyn crate::studio_api::settings::ProjectSettings>,
    ) -> Self {
        self.settings = Some(settings);
        self
    }

    /// What Studio calls the app.
    #[must_use]
    pub fn app_name(mut self, name: impl Into<String>) -> Self {
        self.app_name = Some(name.into());
        self
    }

    /// What Studio brings into the project.
    #[must_use]
    pub fn plans(mut self, plans: Arc<dyn crate::studio_api::plans::ProjectPlans>) -> Self {
        self.plans = Some(plans);
        self
    }

    /// Who writes a workflow asked for in words, for Studio.
    #[must_use]
    pub fn assistant(mut self, assistant: Arc<dyn crate::studio_api::ask::Assistant>) -> Self {
        self.assistant = Some(assistant);
        self
    }

    /// The project's tests, for Studio to run.
    #[must_use]
    pub fn tests(mut self, tests: Arc<dyn crate::studio_api::tests::ProjectTests>) -> Self {
        self.tests = Some(tests);
        self
    }

    /// Optional static frontend / SPA directory served at `/` without shadowing API/system routes.
    pub fn public_dir(mut self, dir: PathBuf) -> Self {
        self.public_dir = Some(dir);
        self
    }

    /// The Inertia shell and client build that routes with `response.page` render with.
    pub fn inertia(mut self, setup: blok_http::Inertia) -> Self {
        self.inertia = Some(Arc::new(setup));
        self
    }

    /// The limits of blok.json `rateLimits`.
    pub fn limits(mut self, limits: blok_http::NamedLimits) -> Self {
        self.limits = Some(Arc::new(limits));
        self
    }

    /// Optional CORS allowed origins (e.g. `["http://localhost:5173"]` or `["*"]`).
    pub fn cors_origins(mut self, origins: Vec<String>) -> Self {
        self.cors_origins = origins;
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

    /// One log line for each HTTP request answered with 4xx or 5xx (`obs add logging`).
    #[must_use]
    pub fn log_refusals(mut self, on: bool) -> Self {
        self.log_refusals = on;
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

    /// The queues Studio's Queues page reads (depth, dead letters) and redrives (CLOUD-6).
    pub fn dispatch_store(mut self, store: Arc<dyn DispatchStore>) -> Self {
        self.dispatch_store = Some(store);
        self
    }

    /// The streams Studio reads and whose groups it moves.
    #[must_use]
    pub fn streams(mut self, streams: crate::studio_api::v1::streams::Streams) -> Self {
        self.streams = Some(streams);
        self
    }

    /// Where HTTP `Idempotency-Key` records live (ADR 0028); routes with `idempotency` need it.
    pub fn http_idempotency(mut self, keys: Arc<dyn IdempotencyKeys>) -> Self {
        self.http_idempotency = Some(keys);
        self
    }

    /// Opt-in: exposes `GET /metrics` in Prometheus text format `0.0.4`.
    pub fn metrics_registry(mut self, registry: Arc<PrometheusMetricsRegistry>) -> Self {
        self.metrics_registry = Some(registry);
        self
    }

    /// Injects a shared [`RealtimeHub`] for WebSocket/SSE presence and broadcasting.
    pub fn realtime_hub(mut self, hub: Arc<RealtimeHub>) -> Self {
        self.realtime_hub = hub;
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
    fn http_config(&self) -> AxumHttpConfig {
        AxumHttpConfig {
            authenticator: self.authenticator.clone(),
            clock: Arc::clone(&self.clock),
            log: self.engine.redact_log(Arc::clone(&self.log)),
            log_refusals: self.log_refusals,
            idempotency: self.http_idempotency.clone(),
            runs: self.journal.clone(),
            inertia: self.inertia.clone(),
            limits: self.limits.clone(),
            live: Some(self.realtime_hub.live_host()),
        }
    }

    fn fallback(&self) -> Fallback {
        let limits = self.limits.clone().map(|limits| Unrouted {
            limits,
            engine: Arc::clone(&self.engine),
            clock: Arc::clone(&self.clock),
        });
        let public = self.public_dir.clone().map(|dir| PublicDir {
            dir,
            production: self.config.security_headers,
        });
        (public, self.inertia.clone(), limits)
    }

    /// A Studio that asks who calls needs a way to answer it: its keys, or the app's tokens.
    fn studio_can_open(&self) -> Result<(), BlokError> {
        let opens = self.authenticator.is_some() || self.access.is_some();
        if opens || !self.config.studio_require_auth {
            return Ok(());
        }
        Err(BlokError::new(
            "missing_authenticator",
            "Studio is enabled with studio_require_auth=true, but it has no database for its keys and no Authenticator (BLOK_JWT_SECRET) is configured.",
            "server",
            ErrorCategory::Configuration,
        ))
    }

    pub fn build(self) -> Result<BlokServer, BlokError> {
        if self.config.enforce_runtime_readiness {
            self.runtime_manager
                .assert_project_ready(&self.project_runtimes, self.binary_probe.as_ref())?;
        }
        let bindings = self.resolve_http_bindings()?;
        let named_mcp = self.config.mcp.servers.values();
        let app_paths: Vec<String> = bindings
            .iter()
            .flat_map(|b| std::iter::once(&b.path).chain(b.aliases.iter().map(|(_, p)| p)))
            .cloned()
            .chain(named_mcp.map(|server| server.path().to_owned()))
            .collect();
        let bindings_count = bindings.len();
        let own_channels = self.own_channels(&bindings);
        let edge = self.edge();
        let wf_count = self.workflows.len();

        let mut router = Router::new()
            .route(
                "/health",
                get(move || async move { Json(json!({ "status": "ok", "workflows": wf_count })) }),
            )
            .merge(build_http_router(
                bindings,
                &self.engine,
                &self.http_config(),
            ))
            .merge(self.guarded(self.openapi_router(), !self.config.public_openapi, false));

        if let Some(panel) = self.connections.clone().filter(|panel| panel.can_connect()) {
            router = router.merge(crate::oauth_callback::router(panel));
        }

        let (mcp, mcp_paths, mcp_tools_count) = self.mcp_router()?;
        router = router.merge(mcp);

        if let Some(metrics_reg) = self.metrics_registry.clone() {
            router = router.merge(self.guarded(metrics_router(metrics_reg), true, true));
        }

        let fallback = self.fallback();
        let cors_origins = self.cors_origins.clone();
        let realtime_hub = Arc::clone(&self.realtime_hub);

        let rooms = self.build_realtime_router(own_channels)?;
        let sockets = self.build_socketio_router(&app_paths)?;
        for realtime in rooms.into_iter().chain(sockets) {
            router = router.merge(realtime);
        }

        if self.config.enable_studio {
            self.studio_can_open()?;
            if let Some(ingest) = self.ingest_router(&app_paths) {
                router = router.merge(ingest);
            }
        }
        let (serves_studio, asks) = (self.config.enable_studio, self.asks.clone());
        let state = self.into_studio_state();
        let desk = asks.map(|(asks, record)| AskDesk::new(state.clone(), asks, record));
        if serves_studio {
            router = router.merge(studio_router(state));
        }

        router = attach_public_and_cors(router, fallback, cors_origins);

        Ok(BlokServer {
            router: with_edge(router, edge),
            realtime_hub,
            bindings_count,
            mcp_tools_count,
            mcp_paths,
            desk: desk.map(Arc::new),
        })
    }

    /// Studio alone, for a process that is not the app's (`blokctl studio serve`): none of the
    /// app's routes, always behind a sign-in.
    pub fn build_studio(mut self, apart: Apart) -> Result<BlokServer, BlokError> {
        self.config.enable_studio = true;
        self.config.studio_require_auth = true;
        self.studio_can_open()?;
        self.apart = Some(Arc::new(apart));
        let edge = self.edge();
        let realtime_hub = Arc::clone(&self.realtime_hub);
        let mut router = Router::new()
            .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
            .route(
                "/",
                get(|| async { axum::response::Redirect::temporary("/__blok/studio/") }),
            );
        if let Some(panel) = self.connections.clone().filter(|panel| panel.can_connect()) {
            router = router.merge(crate::oauth_callback::router(panel));
        }
        let router = router.merge(studio_router(self.into_studio_state()));
        Ok(BlokServer {
            router: with_edge(router, edge),
            realtime_hub,
            bindings_count: 0,
            mcp_tools_count: 0,
            mcp_paths: Vec::new(),
            desk: None,
        })
    }

    /// Studio of one project behind a [`Gate`](crate::studio_api::gate::Gate), which alone says who
    /// calls: a key or a token of the app opens nothing in it.
    pub fn build_studio_behind(
        mut self,
        panel: &str,
        apart: Apart,
    ) -> Result<BlokServer, BlokError> {
        self.tickets_from = Some(panel.into());
        self.build_studio(apart)
    }

    /// The MCP servers that answer (blok.json `mcp`), where, and how many tools the app has.
    fn mcp_router(&self) -> Result<(Router, Vec<String>, usize), BlokError> {
        let (mut router, mut paths, mut count) = (Router::new(), Vec::new(), 0);
        if !self.config.enable_mcp {
            return Ok((router, paths, count));
        }
        for (config, server) in self.build_mcp_servers()? {
            let tools = server.tools().len();
            count += tools;
            if config.answers(tools) {
                router = router.merge(mcp_axum_router(Arc::new(server)));
                paths.push(config.path().to_owned());
            }
        }
        Ok((router, paths, count))
    }

    /// `GET /openapi.json`, its document written on the first request: on a big project that
    /// takes a while, which `blokctl dev` would otherwise pay on every reload.
    fn openapi_router(&self) -> Router {
        let (title, version) = (self.config.title.clone(), self.config.version.clone());
        let (workflows, shapes) = (Arc::clone(&self.workflows), Arc::clone(&self.shapes));
        let doc = Arc::new(OnceLock::new());
        Router::new().route(
            "/openapi.json",
            get(move || {
                let doc = Arc::clone(&doc);
                let (title, version) = (title.clone(), version.clone());
                let (workflows, shapes) = (Arc::clone(&workflows), Arc::clone(&shapes));
                async move {
                    Json(
                        doc.get_or_init(|| openapi_document(&title, &version, &workflows, &shapes))
                            .clone(),
                    )
                }
            }),
        )
    }

    /// What [`with_edge`] needs from the config, taken before `build` gives `self` to Studio.
    fn edge(&self) -> Edge {
        Edge {
            origin_secrets: self.config.origin_secrets(),
            security_headers: self.config.security_headers,
            deploy_id: self.config.deploy_id.clone(),
            protection: self.config.protection.clone(),
            plain_http_cookies: self.config.plain_http_cookies,
            local_only: (!self.config.studio_require_auth)
                .then(|| self.config.dev_allowed_hosts.clone()),
        }
    }

    /// `router` behind the operator guard when production asks for it and `guard` is true;
    /// `scrape` also lets the `BLOK_METRICS_TOKEN` bearer in (for `/metrics` only).
    fn guarded(&self, router: Router, guard: bool, scrape: bool) -> Router {
        if !(guard && self.config.operator_endpoints_require_auth) {
            return router;
        }
        let state = Arc::new(OperatorGuard {
            authenticator: self.authenticator.clone(),
            scrape_token: if scrape {
                self.config.metrics_token.clone()
            } else {
                None
            },
        });
        router.layer(middleware::from_fn_with_state(
            state,
            operator::require_operator,
        ))
    }

    /// OTLP ingest (CLOUD-15, BLOK-275), with Studio and a trace store: open in dev like Studio,
    /// and under the operator guard in production, where `BLOK_OTLP_INGEST_TOKEN` or a
    /// `blok:studio` token is needed. A route of the app on `/v1/traces`, `/v1/logs` or
    /// `/v1/metrics` keeps it; ingest stays under `/__blok/otlp`.
    fn ingest_router(&self, app_paths: &[String]) -> Option<Router> {
        let store = Arc::clone(self.trace_store.as_ref()?);
        let sinks = crate::otlp_ingest::Sinks::new(store, &self.observability);
        let free = |path: &str| !app_paths.iter().any(|route| takes(route, path));
        let router = crate::otlp_ingest::ingest_router(&sinks, free);
        if !self.config.operator_endpoints_require_auth {
            return Some(router);
        }
        let state = Arc::new(OperatorGuard {
            authenticator: self.authenticator.clone(),
            scrape_token: self.config.otlp_ingest_token.clone(),
        });
        Some(router.layer(middleware::from_fn_with_state(
            state,
            operator::require_operator,
        )))
    }

    fn resolve_http_bindings(&self) -> Result<Vec<HttpBinding>, BlokError> {
        let mut bindings = Vec::new();
        let by_id: BTreeMap<&str, &Workflow> = self
            .workflows
            .iter()
            .map(|(id, wf)| (id.as_str(), wf))
            .collect();
        for (wf_id, wf) in self.workflows.iter() {
            if let Some(binding) = http_binding(wf_id, wf, &self.env).map_err(|msg| {
                BlokError::new(
                    "invalid_http_binding",
                    msg,
                    wf_id,
                    ErrorCategory::Configuration,
                )
            })? {
                let aliases = binding.aliases.iter().map(|(_, path)| path);
                let mut paths = std::iter::once(&binding.path).chain(aliases);
                if let Some(path) = paths.find(|path| self.is_reserved(path)) {
                    return Err(BlokError::new(
                        "reserved_http_path",
                        format!("Workflow \"{wf_id}\" cannot bind reserved path \"{path}\"."),
                        wf_id,
                        ErrorCategory::Configuration,
                    ));
                }
                bindings.push(binding.reading_for(&by_id));
            }
        }
        check_routes(&bindings).map_err(|problem| {
            let RouteProblem {
                workflow_id,
                code,
                message,
            } = problem;
            BlokError::new(code, message, workflow_id, ErrorCategory::Configuration)
        })?;
        validate_auth_bindings(&bindings, self.authenticator.as_ref()).map_err(|msg| {
            BlokError::new(
                "missing_authenticator",
                msg,
                "server",
                ErrorCategory::Configuration,
            )
        })?;
        validate_idempotency_bindings(&bindings, self.http_idempotency.is_some()).map_err(
            |msg| {
                BlokError::new(
                    "missing_idempotency_store",
                    msg,
                    "server",
                    ErrorCategory::Configuration,
                )
            },
        )?;
        Ok(bindings)
    }

    /// The channels of live routes, channel triggers and Socket.IO namespaces, which the app keeps for itself.
    fn own_channels(&self, bindings: &[HttpBinding]) -> Vec<String> {
        let live = bindings.iter().filter_map(|b| b.live.as_ref());
        let sockets = self.config.realtime_socketio.iter();
        let triggers = self
            .workflows
            .iter()
            .filter_map(|(_, wf)| wf.trigger.as_ref());
        let started = triggers.filter_map(|t| t.channel.as_ref());
        live.flat_map(|live| live.on.clone())
            .chain(started.flat_map(|channel| channel.on.clone()))
            .chain(sockets.flat_map(SocketIoConfig::channels))
            .collect()
    }

    fn build_realtime_router(&self, live: Vec<String>) -> Result<Option<Router>, BlokError> {
        if !self.config.enable_realtime {
            return Ok(None);
        }
        if self.config.realtime_require_auth && self.authenticator.is_none() {
            return Err(BlokError::new(
                "missing_authenticator",
                "Realtime is enabled with realtime_require_auth=true, but no Authenticator (BLOK_JWT_SECRET) is configured.",
                "server",
                ErrorCategory::Configuration,
            ));
        }
        Ok(Some(realtime_router(RealtimeRouterConfig {
            hub: Arc::clone(&self.realtime_hub),
            authenticator: self.authenticator.clone(),
            require_auth: self.config.realtime_require_auth,
            rules: ChannelRules::new(
                Arc::clone(&self.engine),
                self.config.realtime_authorize.clone(),
            )
            .keeping(live),
        })))
    }

    fn build_socketio_router(&self, app_paths: &[String]) -> Result<Option<Router>, BlokError> {
        let Some(config) = self.config.realtime_socketio.clone() else {
            return Ok(None);
        };
        if let Some(route) = app_paths.iter().find(|route| config.takes_route(route)) {
            return Err(BlokError::new(
                "duplicate_route",
                format!("The route {route} and blok.json realtime.socketio have the same path."),
                "server",
                ErrorCategory::Configuration,
            ));
        }
        socketio_router(SocketIo::new(
            config,
            Arc::clone(&self.realtime_hub),
            Arc::clone(&self.engine),
            Beat::default(),
        ))
        .map(Some)
    }

    /// Whether the host answers at `path`, itself or one of its MCP servers.
    fn is_reserved(&self, path: &str) -> bool {
        let mut named = self.config.mcp.servers.values();
        is_reserved_path(path) || named.any(|server| server.path() == path)
    }

    /// The MCP servers of the app: the one on `/mcp`, and those of blok.json `mcp.servers`.
    fn build_mcp_servers(&self) -> Result<Vec<(McpServerConfig, McpServer)>, BlokError> {
        self.check_mcp_sign_in()?;
        let invalid = |at: &str, why: String| {
            BlokError::new("invalid_mcp_trigger", why, at, ErrorCategory::Configuration)
        };
        let problems = self.config.mcp.problems(|_| true);
        if !problems.is_empty() {
            return Err(invalid("blok.json", problems.join("; ")));
        }
        let mut tools: BTreeMap<Option<&str>, Vec<(String, Workflow)>> = BTreeMap::new();
        for (wf_id, wf) in self.workflows.iter() {
            let Some(tool) = wf.trigger.as_ref().and_then(|t| t.mcp.as_ref()) else {
                continue;
            };
            let known = self.config.mcp.server_of(tool);
            known.map_err(|why| invalid(wf_id, format!("{wf_id}: {why}.")))?;
            let of_server = tools.entry(tool.server.as_deref()).or_default();
            of_server.push((wf_id.clone(), wf.clone()));
        }
        let mut servers = Vec::new();
        for (name, server) in self.config.mcp.all() {
            let config = McpConfig {
                server_name: self.config.title.clone(),
                server_version: self.config.version.clone(),
                authenticator: self.authenticator.clone(),
                server: server.clone(),
            };
            let tools = tools.remove(&name).unwrap_or_default();
            let engine = Arc::clone(&self.engine);
            let built = McpServer::from_workflows(engine, &tools, &self.shapes, config)
                .map_err(|why| invalid("trigger.mcp", why))?;
            servers.push((server.clone(), built));
        }
        Ok(servers)
    }

    /// Refuses a server or a tool that asks for a sign-in the app cannot check.
    fn check_mcp_sign_in(&self) -> Result<(), BlokError> {
        let unmet =
            |a: &blok_domain::AuthPolicy| a.mode == AuthMode::Required && a.verify.is_none();
        if self.authenticator.is_none() {
            let mut asks = self.config.mcp.all().filter_map(|(_, s)| s.auth.as_deref());
            if asks.any(unmet) {
                return Err(BlokError::new(
                    "missing_authenticator",
                    "blok.json mcp.auth requires sign-in, but no Authenticator is configured.",
                    "blok.json",
                    ErrorCategory::Configuration,
                ));
            }
            for (wf_id, wf) in self.workflows.iter() {
                let requires = wf
                    .trigger
                    .as_ref()
                    .and_then(|t| t.mcp.as_ref())
                    .and_then(|m| m.auth.as_ref())
                    .is_some_and(unmet);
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
        Ok(())
    }

    fn into_studio_state(self) -> StudioState {
        StudioState {
            engine: self.engine,
            workflows: self.workflows,
            shapes: self.shapes,
            contracts: self.contracts,
            screens: self.screens,
            dashboards: self.dashboards,
            realtime_hub: self.realtime_hub,
            workflow_sources: self.workflow_sources,
            shelf: self.shelf,
            tables: self.tables,
            files: self.files,
            publisher: self.publisher,
            history: self.history,
            releases: self.releases,
            tests: self.tests,
            plans: self.plans,
            assistant: self.assistant,
            app: self.app_name,
            settings: self.settings,
            clock: self.clock,
            trace_store: self.trace_store,
            metadata_store: self.metadata_store,
            journal: self.journal,
            dispatch_store: self.dispatch_store,
            streams: self.streams,
            runtime_manager: self.runtime_manager,
            project_runtimes: Arc::new(self.project_runtimes),
            binary_probe: self.binary_probe,
            cached_runtimes: Arc::new(OnceLock::new()),
            authenticator: self.authenticator,
            require_auth: self.config.studio_require_auth,
            edge: self.edge,
            access: self.access,
            apart: self.apart,
            fleet: self.fleet,
            tickets_from: self.tickets_from,
            observability: self.observability,
            connections: self.connections,
        }
    }
}

/// Whether an app route's pattern takes `path`: each segment equal, or a parameter.
fn takes(route: &str, path: &str) -> bool {
    let (mut route, mut path) = (route.split('/'), path.split('/'));
    loop {
        match (route.next(), path.next()) {
            (None, None) => return true,
            (Some(rest), Some(_)) if rest.starts_with('*') || rest.starts_with("{*") => {
                return true;
            }
            (Some(part), Some(_)) if part.starts_with([':', '{']) => {}
            (Some(part), Some(segment)) if part == segment => {}
            _ => return false,
        }
    }
}

fn is_reserved_path(path: &str) -> bool {
    matches!(path, "/health" | "/openapi.json" | "/mcp" | "/metrics")
        || path == crate::oauth_callback::CALLBACK_PATH
        || path == "/__blok"
        || path.starts_with("/__blok/")
}

/// What [`with_edge`] puts around the routes.
struct Edge {
    /// What the edge may send; empty when the app is not behind one.
    origin_secrets: Vec<Secret>,
    security_headers: bool,
    deploy_id: Option<String>,
    protection: Option<crate::protection::Protection>,
    /// `blokctl dev`: drop `Secure` from the cookies set (see `operator::plain_http_cookies`).
    plain_http_cookies: bool,
    /// `/__blok` has no sign-in: only this machine, and these names, may use it.
    local_only: Option<local_only::AllowedHosts>,
}

/// The deployment protection (inside), the origin lock, the security headers and the deploy's name
/// (outside, so a refusal carries them too).
fn with_edge(router: Router, edge: Edge) -> Router {
    let protected = match edge.protection {
        Some(p) => router.layer(middleware::from_fn_with_state(
            Arc::new(p),
            crate::protection::protect,
        )),
        None => router,
    };
    let protected = match edge.local_only {
        Some(allowed) => {
            protected.layer(middleware::from_fn_with_state(allowed, local_only::guard))
        }
        None => protected,
    };
    let router = with_security_headers(
        with_origin_lock(protected, edge.origin_secrets),
        edge.security_headers,
    );
    let router = operator::with_deploy_name(router, edge.deploy_id.as_deref());
    let router = if edge.plain_http_cookies {
        router.layer(middleware::from_fn(operator::plain_http_cookies))
    } else {
        router
    };
    crate::around(router, compression())
}

/// gzip or brotli by `Accept-Encoding` (CLOUD-44), as the edge router does (ADR 0053): never a
/// body already encoded, under 32 bytes, an image, gRPC or SSE (`text/event-stream`), a part of
/// a file (`206`), a `101` upgrade, a `204`/`304`, or one marked `Cache-Control: no-transform`.
/// A streamed body stays streamed, compressed chunk by chunk.
fn compression()
-> tower_http::compression::CompressionLayer<impl tower_http::compression::Predicate> {
    use tower_http::compression::predicate::{DefaultPredicate, Predicate as _};
    let worth_it = |status: StatusCode,
                    _: axum::http::Version,
                    headers: &HeaderMap,
                    _: &axum::http::Extensions| {
        let no_transform = headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains("no-transform"));
        !no_transform
            && !matches!(
                status,
                StatusCode::SWITCHING_PROTOCOLS
                    | StatusCode::NO_CONTENT
                    | StatusCode::NOT_MODIFIED
                    | StatusCode::PARTIAL_CONTENT
            )
    };
    tower_http::compression::CompressionLayer::new()
        .gzip(true)
        .br(true)
        .compress_when(DefaultPredicate::new().and(worth_it))
}

/// Behind an edge: [`operator::require_origin`] around every route the server built, since it may
/// give the path back what a proxy changed in it, which must happen before a route is chosen.
fn with_origin_lock(router: Router, secrets: Vec<Secret>) -> Router {
    if secrets.is_empty() {
        return router;
    }
    crate::around(
        router,
        middleware::from_fn_with_state(
            Arc::new(operator::OriginLock::new(secrets)),
            operator::require_origin,
        ),
    )
}

/// Production: [`operator::security_headers`] on every response.
fn with_security_headers(router: Router, on: bool) -> Router {
    if on {
        crate::around(router, middleware::from_fn(operator::security_headers))
    } else {
        router
    }
}

/// What counts the requests to paths nothing answers (blok.json `rateLimits`).
#[derive(Clone)]
struct Unrouted {
    limits: Arc<blok_http::NamedLimits>,
    engine: Arc<Engine>,
    clock: Arc<dyn Clock>,
}

/// The app's `public/` folder.
#[derive(Clone)]
struct PublicDir {
    dir: PathBuf,
    /// `serve`: its files say how long to keep them ([`crate::public_cache`]).
    production: bool,
}

/// What answers a path no route has: `public/`, the page app, the limits.
type Fallback = (
    Option<PublicDir>,
    Option<Arc<blok_http::Inertia>>,
    Option<Unrouted>,
);

fn attach_public_and_cors(
    mut router: Router,
    (public_dir, pages, limits): Fallback,
    cors_origins: Vec<String>,
) -> Router {
    if pages.is_some() {
        router = router.route(blok_http::inertia::PAGE_ERRORS_PATH, get(page_errors));
    }
    if public_dir.is_some() || limits.is_some() {
        router = router.fallback(
            move |peer: Option<ConnectInfo<SocketAddr>>,
                  method: Method,
                  headers: HeaderMap,
                  uri: Uri| {
                answer_unrouted(
                    (public_dir.clone(), pages.clone(), limits.clone()),
                    peer,
                    (method, headers, uri),
                )
            },
        );
    }
    if !cors_origins.is_empty() {
        router = router.layer(middleware::from_fn_with_state(
            Arc::new(cors_origins),
            cors_middleware,
        ));
    }
    router
}

/// A file of `public/`, or the 404 of a path nothing answers, counted by its limit.
async fn answer_unrouted(
    (dir, pages, limits): Fallback,
    peer: Option<ConnectInfo<SocketAddr>>,
    (method, headers, uri): (Method, HeaderMap, Uri),
) -> Response {
    let res = match &dir {
        Some(public) => {
            let dir = public.dir.clone();
            serve_public_spa(dir, pages, method.clone(), headers.clone(), uri.clone()).await
        }
        None => StatusCode::NOT_FOUND.into_response(),
    };
    let res = match &limits {
        Some(on) if res.status() == StatusCode::NOT_FOUND => {
            let by = (on.limits.as_ref(), on.engine.as_ref(), on.clock.as_ref());
            count_unrouted(by, (&method, &uri, &headers), peer.as_ref(), res).await
        }
        _ => res,
    };
    match dir {
        Some(public) if public.production => {
            crate::public_cache::settle(public.dir, uri.path(), res).await
        }
        _ => res,
    }
}

async fn cors_middleware(
    State(allowed): State<Arc<Vec<String>>>,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let allow_val = origin.as_deref().and_then(|o| {
        if allowed.iter().any(|a| a == "*") {
            Some("*".to_owned())
        } else if allowed.iter().any(|a| a == o) {
            Some(o.to_owned())
        } else {
            None
        }
    });
    // A site this list does not name may still be one a route's own `cors` does.
    let mut res = if req.method() == Method::OPTIONS && allow_val.is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    if let Some(val) = allow_val
        && let Ok(hv) = HeaderValue::from_str(&val)
    {
        let headers = res.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
        if val != "*" {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
        }
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "Authorization, Content-Type, X-Requested-With, X-CSRFToken, X-API-Key",
            ),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use blok_engine::EngineBuilder;
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn nested_spa_gets_its_own_index() {
        let dir = std::env::temp_dir().join(format!("blok-spa-nested-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("god-mode")).unwrap();
        std::fs::write(dir.join("index.html"), "<html>web</html>").unwrap();
        std::fs::write(dir.join("god-mode/index.html"), "<html>admin</html>").unwrap();
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let app = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .public_dir(dir.clone())
            .build()
            .unwrap()
            .into_router();
        let nav = "text/html,*/*;q=0.8";
        for (uri, page) in [
            ("/", "web"),
            ("/acme/projects", "web"),
            ("/god-mode", "admin"),
            ("/god-mode/", "admin"),
            ("/god-mode/general/settings", "admin"),
            ("/god-modex/a", "web"),
        ] {
            let req = Request::get(uri).header("accept", nav);
            let r = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{uri}");
            let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
            assert_eq!(body, format!("<html>{page}</html>").as_bytes(), "{uri}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// CLOUD-44/45: a public file is compressed when the client takes it, carries an `ETag` that
    /// answers 304, and serves byte ranges (206, 416 past its end); a small body stays plain.
    #[tokio::test]
    async fn public_files_are_compressed_revalidated_and_ranged() {
        let dir = std::env::temp_dir().join(format!("blok-edge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = "<html>".to_string() + &"hello blok ".repeat(400) + "</html>";
        std::fs::write(dir.join("index.html"), &big).unwrap();
        std::fs::write(dir.join("tiny.txt"), "hi").unwrap();
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let app = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .public_dir(dir.clone())
            .build()
            .unwrap()
            .into_router();
        let send = |req: axum::http::request::Builder| {
            let app = app.clone();
            async move { app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap() }
        };
        for enc in ["gzip", "br"] {
            let r = send(Request::get("/index.html").header("accept-encoding", enc)).await;
            assert_eq!(r.status(), StatusCode::OK);
            assert_eq!(r.headers()["content-encoding"], enc);
        }
        let r = send(Request::get("/tiny.txt").header("accept-encoding", "gzip")).await;
        assert!(r.headers().get("content-encoding").is_none());
        let r = send(Request::get("/index.html")).await;
        assert!(r.headers().get("content-encoding").is_none());
        assert_eq!(r.headers()["accept-ranges"], "bytes");
        let etag = r.headers()["etag"].clone();
        let r = send(Request::get("/index.html").header("if-none-match", etag.clone())).await;
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        let r = send(Request::get("/index.html").header("range", "bytes=0-5")).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r.headers()["content-range"],
            format!("bytes 0-5/{}", big.len()).as_str()
        );
        let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        assert_eq!(body, "<html>".as_bytes());
        let r = send(Request::get("/index.html").header("range", "bytes=-6")).await;
        let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        assert_eq!(body, "/html>".as_bytes());
        let r = send(Request::get("/index.html").header("range", "bytes=99999-")).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        let stale = Request::get("/index.html")
            .header("range", "bytes=0-5")
            .header("if-range", "\"stale\"");
        assert_eq!(send(stale).await.status(), StatusCode::OK);
        let r = send(
            Request::get("/missing/page")
                .header("accept", "application/json")
                .header("accept-encoding", "gzip"),
        )
        .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A page app's routes are its pages: no `index.html` fallback (the one its Vite build leaves
    /// is the client's dev entry), and the build's hidden files are never served.
    #[tokio::test]
    async fn a_page_app_serves_its_assets_but_no_index_fallback_or_hidden_files() {
        let dir = std::env::temp_dir().join(format!("blok-page-app-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::create_dir_all(dir.join(".vite")).unwrap();
        std::fs::create_dir_all(dir.join(".well-known")).unwrap();
        for (file, text) in [
            ("index.html", "<html>vite entry</html>"),
            ("assets/app.js", "app"),
            (".blok-ssr-url", "http://127.0.0.1:13714/render"),
            (".vite/manifest.json", "{}"),
            (".well-known/security.txt", "Contact: x"),
        ] {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let app = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .inertia(blok_http::Inertia::default())
            .public_dir(dir.clone())
            .build()
            .unwrap()
            .into_router();
        for (uri, status) in [
            ("/assets/app.js", StatusCode::OK),
            ("/.well-known/security.txt", StatusCode::OK),
            ("/nope", StatusCode::NOT_FOUND),
            ("/.blok-ssr-url", StatusCode::NOT_FOUND),
            ("/.vite/manifest.json", StatusCode::NOT_FOUND),
        ] {
            let req = Request::get(uri).header("accept", "text/html,*/*;q=0.8");
            let r = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), status, "{uri}");
        }
        // The script for the errors no page can show (BLOK-254), kept by browsers.
        let req = Request::get(blok_http::inertia::PAGE_ERRORS_PATH);
        let r = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            r.headers()["content-type"],
            "text/javascript; charset=utf-8"
        );
        assert!(
            r.headers()["cache-control"]
                .to_str()
                .unwrap()
                .contains("immutable")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn serves_public_spa_without_shadowing_api() {
        let dir = std::env::temp_dir().join(format!("blok-spa-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<html>plane-ui</html>").unwrap();
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let app = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .public_dir(dir.clone())
            .build()
            .unwrap()
            .into_router();

        let nav = "text/html,application/xhtml+xml,*/*;q=0.8";
        for uri in ["/", "/workspaces/acme/issues"] {
            let req = Request::get(uri).header("accept", nav);
            let r = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
        // A link preview or a crawler takes anything, and gets the front page (CLOUD-293).
        for accept in ["*/*", "text/plain, */*;q=0.1", ""] {
            let mut req = Request::get("/");
            if !accept.is_empty() {
                req = req.header("accept", accept);
            }
            let r = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{accept}");
            let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
            assert_eq!(body, "<html>plane-ui</html>".as_bytes(), "{accept}");
        }
        // Only a browser navigation gets the page: an API call to an unknown route gets JSON.
        for (method, accept, uri) in [
            ("GET", nav, "/api/missing"),
            ("GET", "application/json", "/v1/nope"),
            ("GET", "application/json", "/"),
            ("GET", "*/*", "/v1/projects/x/nope"),
            ("POST", nav, "/auth/nope"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header("accept", accept);
            let r = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "{method} {uri}");
            let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["error"], "not_found", "{method} {uri}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cors_middleware_allows_configured_origin_only() {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let app = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .cors_origins(vec!["http://localhost:5173".to_owned()])
            .build()
            .unwrap()
            .into_router();

        let pre = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/health")
                    .header(header::ORIGIN, "http://localhost:5173")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pre.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            pre.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "http://localhost:5173"
        );
        let blocked = app
            .oneshot(
                Request::get("/health")
                    .header(header::ORIGIN, "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            blocked
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none()
        );
    }
}
