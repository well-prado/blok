//! Modular Studio API compatible with `apps/studio` (`/__blok/*`) and `/__blok/api/*`.

pub mod catalog;
pub mod dashboards;
pub mod edge;
pub mod files;
pub mod history;
pub mod metadata;
pub mod observability;
pub mod plans;
pub mod queues;
mod run_filter;
pub mod runs;
pub mod runtimes;
pub mod settings;
pub mod shelf;
pub mod static_ui;
pub mod tests;
pub mod trace_view;
pub mod v1;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use blok_domain::{
    Lines, NodeContract, Problem, ProjectRuntimeConfig, Workflow, WorkflowShape, pointer_in_file,
};
use blok_engine::{
    Clock, DispatchStore, Engine, HostBinaryProbe, RunJournal, RuntimeManager, StudioMetadataStore,
    TraceStore,
};
use blok_http::{Authenticator, HeaderValue, HttpRequest};
use serde_json::{Value, json};

/// The scope a token needs for Studio under `serve --studio`: it reads every run, signals and
/// resumes them, so an app's own roles (a merchant's `admin`) never reach it.
pub const STUDIO_SCOPE: &str = "blok:studio";

/// The file a workflow was read from, as it was when it loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowSource {
    /// From the project's folder, with `/`: `workflows/v1/orders/create/create.json`.
    pub file: String,
    /// `json`, `rust` or `typescript`.
    pub language: &'static str,
    /// SHA-256 of the file.
    pub hash: String,
    /// The first and last line of each entry, by its JSON pointer in the file's workflow.
    pub lines: BTreeMap<String, (u32, u32)>,
    /// Entries BLOK put before the file's own, for its access rule.
    pub added: usize,
}

impl WorkflowSource {
    /// Says where in this file a problem of its workflow is.
    pub fn locate(&self, problem: &mut Problem) {
        problem.file = Some(self.file.clone());
        let at = problem.at.take();
        problem.at = at.and_then(|at| pointer_in_file(&at, self.added));
        let lines = problem.at.as_ref().and_then(|at| self.lines.get(at));
        problem.lines = lines.map(|&(first, last)| Lines { first, last });
    }
}

pub type WorkflowSources = BTreeMap<String, WorkflowSource>;

/// Dependencies injected into the modular Studio API router (all segregated ISP ports are optional).
#[derive(Clone)]
pub struct StudioState {
    /// The app's name (`blok.json` `"name"`).
    pub app: Option<String>,
    pub engine: Arc<Engine>,
    pub workflows: Arc<Vec<(String, Workflow)>>,
    /// What the workflows were checked into, to check an edit of one without the others.
    pub shapes: Arc<BTreeMap<String, WorkflowShape>>,
    pub contracts: Arc<Vec<NodeContract>>,
    pub studio_dist_dir: Option<PathBuf>,
    /// The app's `dashboards/` folder, served read-only at `/__blok/api/dashboards`.
    pub dashboards_dir: Option<PathBuf>,
    /// Says when the process is closing, so a live view ends instead of holding it open.
    pub realtime_hub: Arc<crate::realtime::RealtimeHub>,
    /// The file each workflow was read from, by workflow id.
    pub workflow_sources: Arc<WorkflowSources>,
    /// What the project knows of its nodes beside their contracts, and what it could add.
    pub shelf: Option<Arc<dyn shelf::Shelf>>,
    /// The project's workflow files, where they may be edited (`blokctl dev`).
    pub files: Option<Arc<dyn files::ProjectFiles>>,
    /// The versions of each workflow: Git's, or the published releases'.
    pub history: Option<Arc<dyn history::History>>,
    /// The project at each release `serve` wrote (BLOK-449).
    pub releases: Option<Arc<blok_engine::releases::Releases>>,
    /// The project's tests, under `blokctl dev` only (BLOK-445).
    pub tests: Option<Arc<dyn tests::ProjectTests>>,
    /// Bringing nodes, blocks and files into the project, under `blokctl dev` only (BLOK-446).
    pub plans: Option<Arc<dyn plans::ProjectPlans>>,
    /// What the project is set to (BLOK-450).
    pub settings: Option<Arc<dyn settings::ProjectSettings>>,
    pub clock: Arc<dyn Clock>,
    pub trace_store: Option<Arc<dyn TraceStore>>,
    pub metadata_store: Option<Arc<dyn StudioMetadataStore>>,
    pub journal: Option<Arc<dyn RunJournal>>,
    /// The app's queues (`/__blok/api/queues*`); none answers 501.
    pub dispatch_store: Option<Arc<dyn DispatchStore>>,
    /// The app's streams (`/__blok/api/v1/streams*`); none answers 501.
    pub streams: Option<v1::streams::Streams>,
    pub runtime_manager: Arc<RuntimeManager>,
    pub project_runtimes: Arc<ProjectRuntimeConfig>,
    pub binary_probe: Arc<dyn HostBinaryProbe>,
    pub cached_runtimes: Arc<OnceLock<Value>>,
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub require_auth: bool,
    /// The edge in front of the app (`blok.json` `"edge"`), for Studio's edge panel.
    pub edge: Option<Arc<dyn edge::EdgeStatus>>,
    /// BLOK's own metrics, logs and alerts (`blokctl obs add .. --backend blok`).
    pub observability: observability::Backends,
    /// The app's connections, for the Connections screen; none answers 409.
    pub connections: Option<Arc<dyn v1::connections::ConnectionsPanel>>,
}

impl std::fmt::Debug for StudioState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioState")
            .field("workflows", &self.workflows.len())
            .field("contracts", &self.contracts.len())
            .field("has_trace_store", &self.trace_store.is_some())
            .field("has_metadata_store", &self.metadata_store.is_some())
            .field("has_journal", &self.journal.is_some())
            .field("has_edge", &self.edge.is_some())
            .field("has_connections", &self.connections.is_some())
            .field("has_dispatch_store", &self.dispatch_store.is_some())
            .finish_non_exhaustive()
    }
}

/// Mounts all Studio API endpoints and optional static SPA UI under `/__blok`.
pub fn studio_router(state: StudioState) -> Router {
    let require_auth = state.require_auth;
    let auth_state = state.clone();
    let router = Router::new()
        .merge(catalog::router())
        .merge(runs::router())
        .merge(metadata::router())
        .merge(dashboards::router())
        .merge(queues::router())
        .merge(runtimes::router())
        .merge(edge::router())
        .merge(observability::router())
        .merge(v1::router())
        .merge(static_ui::router())
        .with_state(state);
    if require_auth {
        router.layer(middleware::from_fn_with_state(
            auth_state,
            require_studio_auth,
        ))
    } else {
        router
    }
}

async fn require_studio_auth(
    State(state): State<StudioState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(auth) = &state.authenticator else {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(
                json!({ "error": "unauthenticated", "message": "Studio authentication required." }),
            ),
        )
            .into_response();
    };
    let mut headers = BTreeMap::new();
    for (name, val) in req.headers() {
        if let Ok(s) = val.to_str() {
            headers.insert(
                name.as_str().to_ascii_lowercase(),
                HeaderValue::Single(s.to_owned()),
            );
        }
    }
    let http_req = HttpRequest {
        method: req.method().as_str().to_owned(),
        headers,
        ..HttpRequest::default()
    };
    if blok_http::cross_site_cookie_write(&http_req) {
        let message = "A page on another site sent this request.";
        let body = json!({ "error": "cross_origin_request", "message": message });
        return (StatusCode::FORBIDDEN, axum::Json(body)).into_response();
    }
    let Some(principal) = auth.authenticate(&http_req).await else {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({ "error": "unauthenticated", "message": "Valid bearer token required for Studio." })),
        )
            .into_response();
    };
    if !principal.has_all_scopes(&[STUDIO_SCOPE.to_owned()]) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "error": "forbidden",
                "message": format!("Studio needs a token with the scope \"{STUDIO_SCOPE}\"."),
            })),
        )
            .into_response();
    }
    // Handlers that record who acted (abandon) read it.
    req.extensions_mut().insert(principal);
    next.run(req).await
}
