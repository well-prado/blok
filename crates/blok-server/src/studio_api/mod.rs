//! Modular Studio API compatible with `apps/studio` (`/__blok/*`) and `/__blok/api/*`.

pub(crate) mod access;
pub mod apart;
pub mod ask;
pub mod catalog;
pub mod dashboards;
pub mod edge;
pub mod files;
pub mod fleet;
pub mod fleet_rules;
pub mod gate;
pub mod history;
pub mod metadata;
pub mod observability;
pub mod plans;
pub mod publish;
pub mod queues;
mod run_filter;
pub mod run_numbers;
pub mod runs;
pub mod runtimes;
pub mod screens;
pub mod settings;
pub mod shelf;
pub mod static_ui;
pub mod tests;
pub mod trace_view;
pub mod v1;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::middleware;
use blok_domain::{
    Lines, NodeContract, Problem, ProjectRuntimeConfig, Workflow, WorkflowShape, pointer_in_file,
};
use blok_engine::studio_access::StudioAccess;
use blok_engine::table_look::TableLook;
use blok_engine::{
    Clock, DispatchStore, Engine, HostBinaryProbe, RunJournal, RuntimeManager, StudioMetadataStore,
    TraceStore,
};
use blok_http::Authenticator;
use serde_json::Value;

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
    /// Studio's own pages.
    pub screens: screens::Screens,
    /// The app's `dashboards/`, served read-only at `/__blok/api/dashboards`.
    pub dashboards: Option<dashboards::Dashboards>,
    /// Says when the process is closing, so a live view ends instead of holding it open.
    pub realtime_hub: Arc<crate::realtime::RealtimeHub>,
    /// The file each workflow was read from, by workflow id.
    pub workflow_sources: Arc<WorkflowSources>,
    /// What the project knows of its nodes beside their contracts, and what it could add.
    pub shelf: Option<Arc<dyn shelf::Shelf>>,
    /// The project's workflow files, where they may be edited (`blokctl dev`).
    pub files: Option<Arc<dyn files::ProjectFiles>>,
    /// The way of what was saved to the branch that is deployed (BLOK-458).
    pub publisher: Option<Arc<dyn publish::Publisher>>,
    /// The versions of each workflow: Git's, or the published releases'.
    pub history: Option<Arc<dyn history::History>>,
    /// The project at each release `serve` wrote (BLOK-449).
    pub releases: Option<Arc<blok_engine::releases::Releases>>,
    /// The project's tests, under `blokctl dev` only (BLOK-445).
    pub tests: Option<Arc<dyn tests::ProjectTests>>,
    /// Bringing nodes, blocks and files into the project, under `blokctl dev` only (BLOK-446).
    pub plans: Option<Arc<dyn plans::ProjectPlans>>,
    /// Asking for a workflow in words, under `blokctl dev` only (BLOK-451).
    pub assistant: Option<Arc<dyn ask::Assistant>>,
    /// What the project is set to (BLOK-450).
    pub settings: Option<Arc<dyn settings::ProjectSettings>>,
    pub clock: Arc<dyn Clock>,
    pub trace_store: Option<Arc<dyn TraceStore>>,
    pub metadata_store: Option<Arc<dyn StudioMetadataStore>>,
    pub journal: Option<Arc<dyn RunJournal>>,
    /// The app's queues (`/__blok/api/queues*`); none answers 501.
    pub dispatch_store: Option<Arc<dyn DispatchStore>>,
    /// The app's own tables (`/__blok/api/v1/tables*`); none answers 409.
    pub tables: Option<Arc<dyn TableLook>>,
    /// The app's streams (`/__blok/api/v1/streams*`); none answers 501.
    pub streams: Option<v1::streams::Streams>,
    pub runtime_manager: Arc<RuntimeManager>,
    pub project_runtimes: Arc<ProjectRuntimeConfig>,
    pub binary_probe: Arc<dyn HostBinaryProbe>,
    pub cached_runtimes: Arc<OnceLock<Value>>,
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub require_auth: bool,
    /// Studio's keys, sessions and record of actions, in the app's database.
    pub access: Option<Arc<dyn StudioAccess>>,
    /// Set when this is not the app's own process: who does what this one cannot.
    pub apart: Option<Arc<apart::Apart>>,
    /// The app's processes, each with its own numbers and lines.
    pub fleet: Option<Arc<fleet::Fleet>>,
    /// Set behind a [`gate::Gate`], which alone says who calls: the panel it takes tickets from.
    pub tickets_from: Option<Arc<str>>,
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
    let screens = screens::router().with_state(state.clone());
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
        .merge(access::sign_in::router())
        .with_state(state);
    let router = if require_auth {
        router.layer(middleware::from_fn_with_state(auth_state, access::guard))
    } else {
        router
    };
    router.merge(screens)
}
