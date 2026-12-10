//! `SqlStore` connection management, schema bootstrap, and DRY SQL helpers.

use std::sync::Once;

use blok_domain::{BlokError, ErrorCategory};
use sqlx::AnyPool;
use sqlx::any::AnyPoolOptions;

use crate::schema::SCHEMA_STATEMENTS;

static INSTALL_DRIVERS: Once = Once::new();

fn ensure_drivers() {
    INSTALL_DRIVERS.call_once(sqlx::any::install_default_drivers);
}

/// Unified SQLite + PostgreSQL persistence store backed by `sqlx::AnyPool`.
#[derive(Debug, Clone)]
pub struct SqlStore {
    pub(crate) pool: AnyPool,
    pub(crate) is_postgres: bool,
}

impl SqlStore {
    /// Connects to a SQLite (`sqlite://...`, `sqlite::memory:`) or PostgreSQL (`postgres://...`) URL
    /// and ensures the Blok schema is initialized idempotently.
    pub async fn connect(database_url: &str) -> Result<Self, BlokError> {
        let is_sqlite = database_url.starts_with("sqlite");
        let max_conns = if is_sqlite { 1 } else { 10 };
        Self::connect_with_max_connections(database_url, max_conns).await
    }

    /// Connects with an explicit pool size limit and runs idempotent schema initialization.
    pub async fn connect_with_max_connections(
        database_url: &str,
        max_connections: u32,
    ) -> Result<Self, BlokError> {
        ensure_drivers();
        let is_postgres = database_url.starts_with("postgres");
        let pool = AnyPoolOptions::new()
            .max_connections(max_connections)
            .connect(database_url)
            .await
            .map_err(|err| map_sql_err("connect", &err))?;
        let store = Self { pool, is_postgres };
        if !is_postgres && !database_url.contains(":memory:") {
            let _ = sqlx::query("PRAGMA journal_mode = WAL")
                .execute(&store.pool)
                .await;
            let _ = sqlx::query("PRAGMA busy_timeout = 5000")
                .execute(&store.pool)
                .await;
        }
        store.migrate().await?;
        Ok(store)
    }

    /// Convenience constructor for an isolated in-memory SQLite database.
    pub async fn in_memory_sqlite() -> Result<Self, BlokError> {
        Self::connect_with_max_connections("sqlite::memory:", 1).await
    }

    /// Wraps an already-configured `sqlx::AnyPool` (Dependency Inversion).
    pub fn from_pool(pool: AnyPool) -> Self {
        Self {
            pool,
            is_postgres: false,
        }
    }

    /// Runs idempotent DDL statements to create all Blok tables and indices.
    pub async fn migrate(&self) -> Result<(), BlokError> {
        for stmt in SCHEMA_STATEMENTS {
            sqlx::query(stmt)
                .execute(&self.pool)
                .await
                .map_err(|err| map_sql_err("migrate", &err))?;
        }
        // Best-effort additive migration for existing SQLite/Postgres DBs created before auth_json existed.
        let _ = sqlx::query("ALTER TABLE blok_runs ADD COLUMN auth_json TEXT")
            .execute(&self.pool)
            .await;
        Ok(())
    }

    /// Closes the underlying SQL pool gracefully.
    pub async fn close(self) {
        self.pool.close().await;
    }
}

pub(crate) fn to_i64(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

pub(crate) fn from_i64(val: i64) -> u64 {
    u64::try_from(val).unwrap_or(0)
}

pub(crate) fn u32_from_i64(val: i64) -> u32 {
    u32::try_from(val).unwrap_or(0)
}

pub(crate) fn map_sql_err(op: &str, err: &sqlx::Error) -> BlokError {
    BlokError::new(
        "store_sql_error",
        format!("SQL store operation \"{op}\" failed: {err}"),
        "store.sql",
        ErrorCategory::Dependency,
    )
}

pub(crate) fn map_json_err(op: &str, err: &serde_json::Error) -> BlokError {
    BlokError::new(
        "store_json_error",
        format!("SQL store JSON codec during \"{op}\" failed: {err}"),
        "store.sql",
        ErrorCategory::Internal,
    )
}
