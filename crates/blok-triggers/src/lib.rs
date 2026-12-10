//! Blok transport & trigger adapters (Clean Architecture Ring 3).
//!
//! All protocol rules stay in `blok-domain` / `blok-http` / `blok-engine`; this crate only adapts
//! external transports: Axum HTTP, distributed Cron, Queue/Outbox worker, MCP JSON-RPC 2.0,
//! and host OS binary probing for modular pluggable runtimes.
#![forbid(unsafe_code)]

pub mod cron;
pub mod http_axum;
pub mod local_worker;
pub mod mcp;
pub mod probe;
pub mod queue;

pub use cron::{CronJob, CronScheduler, CronTickOutcome};
pub use http_axum::{AxumHttpConfig, build_http_router, openapi_router};
pub use local_worker::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PersistentLocalWorker,
    discover_local_handler,
};
pub use mcp::{McpConfig, McpServer, McpToolDef, mcp_axum_router};
pub use probe::SystemBinaryProbe;
pub use queue::{QueueJobOutcome, QueueWorker};
