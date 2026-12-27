//! Unified SQLite + PostgreSQL persistence adapter implementing all 6 segregated ISP traits (Ring 3).
//!
//! Replaces 4,894 LOC of duplicated SQLite/Postgres/InMemory stores from Blok 2.x with ONE
//! portable ANSI SQL implementation backed by `sqlx::AnyPool` and verified by the shared
//! LSP Store Conformance & Crash-Replay Chaos Suite.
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

mod admin;
mod alerts;
mod app_migrations;
mod cancel;
mod describe;
mod dispatch;
mod dispatch_ranked;
mod dispatch_waiting;
mod external;
mod failures;
mod forget;
mod gateway;
mod idempotency;
mod journal;
mod kv;
mod kv_notes;
mod leases;
mod metadata;
mod objects;
mod outside_spans;
mod pause_news;
mod reach;
mod realtime;
mod rest_look;
mod retention;
mod run_counts;
mod run_labels;
mod run_search;
mod schema;
mod scratch;
mod seal;
pub mod segments;
mod shape;
mod store;
mod studio_access;
mod studio_asks;
mod table_look;
mod trace;
mod wake;
mod wake_send;

pub use admin::PgAdmin;
pub use app_migrations::{APP_SCOPE, AppMigration, AppliedMigration};
pub use describe::{DescribedColumn, DescribedQueries, describe_queries, describe_queries_report};
pub use external::{ExternalDatabases, close_idle_external};
pub use kv::{KV_CACHE_ENTRIES, KV_CHANNEL, SqlKv};
pub use objects::SqlObjects;
pub use realtime::{
    REALTIME_CHANNEL, REALTIME_MAX_BYTES, SECRETS_CHANNEL, realtime_listen, secrets_listen,
    wake_listen,
};
pub use rest_look::RestLook;
pub use retention::{RETENTION_BATCH, RetentionAges, RetentionReport};
pub use scratch::ScratchDatabase;
pub use seal::JournalSeal;
pub use segments::{FsyncPolicy, SegmentConfig, SegmentStore};
pub use store::SqlStore;
pub use trace::RunGauge;
