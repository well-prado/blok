//! Unified SQLite + PostgreSQL persistence adapter implementing all 6 segregated ISP traits (Ring 3).
//!
//! Replaces 4,894 LOC of duplicated SQLite/Postgres/InMemory stores from Blok 2.x with ONE
//! portable ANSI SQL implementation backed by `sqlx::AnyPool` and verified by the shared
//! LSP Store Conformance & Crash-Replay Chaos Suite.
#![forbid(unsafe_code)]

mod dispatch;
mod gateway;
mod idempotency;
mod journal;
mod leases;
mod metadata;
mod schema;
mod store;
mod trace;

pub use store::SqlStore;
