//! Blok transport & trigger adapters (Clean Architecture Ring 3).
//!
//! All protocol rules stay in `blok-domain` / `blok-http` / `blok-engine`; this crate only adapts
//! external transports: Axum HTTP, distributed Cron, Queue/Outbox worker, MCP JSON-RPC 2.0,
//! and host OS binary probing for modular pluggable runtimes.
// One audited `unsafe` block: a worker's parent-death signal, set between fork and exec
// (`local_worker::die_with_host`).
#![deny(unsafe_code)]

pub mod channel;
pub mod cron;
pub mod http_axum;
pub mod local_worker;
pub mod mcp;
pub mod polyglot;
pub mod probe;
pub mod queue;
pub mod stream;
pub mod stream_source;
pub mod syntax_check;

pub use channel::ChannelWorker;
pub use cron::{CRON_MARKS, CronJob, CronScheduler, CronTickOutcome};
pub use http_axum::{
    AxumHttpConfig, RouteProblem, build_http_router, caller_addr, check_routes, count_unrouted,
    openapi_router, path_shape,
};
pub use local_worker::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PersistentLocalWorker, Reload,
    WorkerLaunch, WorkerOutputSink, discover_local_handler, hide_from_own_user,
    set_worker_output_sink, without_server_secrets,
};
pub use mcp::{McpConfig, McpServer, McpToolDef, mcp_axum_router};
pub use polyglot::{
    POLYGLOT_REQUIRE_ENV, PolyHandler, PolyLang, PolyWorkers, PolyglotHost, PolyglotNodeHandler,
    PolyglotWorkers, discover_poly_handler, poly_build_dir, polyglot_required,
    prepare_poly_workers, type_files, types_dir_name,
};
pub use probe::{SystemBinaryProbe, route_tools, tool_binary};
pub use queue::{Claimed, QueueJobOutcome, QueueWorker};
pub use stream::{PartitionPoll, STREAM_LEASE_MS, StreamWorker, retry_after_ms};
pub use stream_source::{SourcePoll, SourceWorker};
pub use syntax_check::{check_handler_syntax, syntax_check_command};
