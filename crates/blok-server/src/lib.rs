//! Blok Server Composition Root & modular Studio API (Clean Architecture Ring 4).
//!
//! Unites `Engine`, `RuntimeManager`, `blok-triggers` (Axum HTTP, MCP, `OpenAPI` 3.1),
//! and modular Studio endpoints (`/__blok/api/{runs,metadata,runtimes}`) without singletons.
#![forbid(unsafe_code)]

pub mod app;
pub mod metrics;
pub mod realtime;
pub mod studio_api;
pub mod telemetry;

pub use app::{BlokServer, BlokServerBuilder, ServerConfig};
pub use metrics::{CompositeSpanSink, PrometheusMetricsRegistry, metrics_router};
pub use realtime::{
    ChannelSummary, PresenceGuard, PresenceMember, RealtimeEvent, RealtimeHub,
    RealtimeRouterConfig, realtime_router,
};
pub use telemetry::{JsonLogger, OtlpSpanSink, build_otlp_payload};
