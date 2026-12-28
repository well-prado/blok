//! Blok Server Composition Root & modular Studio API (Clean Architecture Ring 4).
//!
//! Unites `Engine`, `RuntimeManager`, `blok-triggers` (Axum HTTP, MCP, `OpenAPI` 3.1),
//! and modular Studio endpoints (`/__blok/api/{runs,metadata,runtimes}`) without singletons.
#![forbid(unsafe_code)]

/// `eprintln!` that hands stderr the whole line in one write. std's writes each format piece
/// apart (stderr is unbuffered), so container logs showed one line as several entries.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let line = format!("{}\n", format_args!($($arg)*));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

pub mod app;
pub mod around;
pub mod health;
pub mod http_client;
pub mod local_only;
pub mod metrics;
mod node_log;
pub mod oauth_callback;
pub mod operator;
pub mod otlp;
pub mod otlp_ingest;
pub mod outbound;
pub mod protection;
mod public_cache;
pub mod realtime;
mod refusals;
pub mod studio_api;
pub mod telemetry;
mod trust;
/// W3C Trace Context; lives in the engine, which hands it to nodes (ADR 0031).
pub use blok_engine::trace_context;

pub use app::{BlokServer, BlokServerBuilder, ServerConfig};
pub use around::around;
pub use health::{Readiness, ReadyCheck, with_ready};
pub use http_client::ReqwestHttpClient;
pub use metrics::{
    CompositeSpanSink, MeteredSqlGateway, PrometheusMetricsRegistry, metrics_router,
};
pub use otlp::OtlpTraceStore;
pub use outbound::{OutboundGuard, is_internal as is_internal_address};
pub use realtime::{
    ChannelRules, ChannelSummary, PresenceGuard, PresenceMember, RealtimeBackplane, RealtimeEvent,
    RealtimeHub, RealtimeRouterConfig, SocketIoConfig, SocketNamespace, realtime_router,
};
pub use telemetry::{JsonLogger, LineSink, OtlpSpanSink, build_otlp_payload, observe_request};
pub use trace_context::TraceContext;
pub use trust::{with_authority, with_extra_roots};
