//! Blok Server Composition Root & modular Studio API (Clean Architecture Ring 4).
//!
//! Unites `Engine`, `RuntimeManager`, `blok-triggers` (Axum HTTP, MCP, `OpenAPI` 3.1),
//! and modular Studio endpoints (`/__blok/api/{runs,metadata,runtimes}`) without singletons.
#![forbid(unsafe_code)]

pub mod app;
pub mod studio_api;

pub use app::{BlokServer, BlokServerBuilder, ServerConfig};
