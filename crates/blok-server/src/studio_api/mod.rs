//! Modular Studio API compatible with `apps/studio` (`/__blok/*`) and `/__blok/api/*`.

pub mod catalog;
pub mod metadata;
pub mod runs;
pub mod runtimes;
pub mod static_ui;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use blok_domain::{NodeContract, ProjectRuntimeConfig, Workflow};
use blok_engine::{
    Clock, Engine, HostBinaryProbe, RunJournal, RuntimeManager, StudioMetadataStore, TraceStore,
};

/// Dependencies injected into the modular Studio API router (all segregated ISP ports are optional).
#[derive(Clone)]
pub struct StudioState {
    pub engine: Arc<Engine>,
    pub workflows: Arc<Vec<(String, Workflow)>>,
    pub contracts: Arc<Vec<NodeContract>>,
    pub studio_dist_dir: Option<PathBuf>,
    pub clock: Arc<dyn Clock>,
    pub trace_store: Option<Arc<dyn TraceStore>>,
    pub metadata_store: Option<Arc<dyn StudioMetadataStore>>,
    pub journal: Option<Arc<dyn RunJournal>>,
    pub runtime_manager: Arc<RuntimeManager>,
    pub project_runtimes: Arc<ProjectRuntimeConfig>,
    pub binary_probe: Arc<dyn HostBinaryProbe>,
}

impl std::fmt::Debug for StudioState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioState")
            .field("workflows", &self.workflows.len())
            .field("contracts", &self.contracts.len())
            .field("has_trace_store", &self.trace_store.is_some())
            .field("has_metadata_store", &self.metadata_store.is_some())
            .field("has_journal", &self.journal.is_some())
            .finish_non_exhaustive()
    }
}

/// Mounts all Studio API endpoints and optional static SPA UI under `/__blok`.
pub fn studio_router(state: StudioState) -> Router {
    Router::new()
        .merge(catalog::router())
        .merge(runs::router())
        .merge(metadata::router())
        .merge(runtimes::router())
        .merge(static_ui::router())
        .with_state(state)
}
