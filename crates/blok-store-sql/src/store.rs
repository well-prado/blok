//! `SqlStore` connection management, schema bootstrap, and DRY SQL helpers.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Once};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::TraceStore;
use sqlx::any::AnyPoolOptions;
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyConnection, AnyPool, Connection};

use crate::schema::SCHEMA_STATEMENTS;
use crate::trace::TraceQueue;

static INSTALL_DRIVERS: Once = Once::new();

/// Settings for a SQLite file connection. In WAL mode `synchronous = NORMAL` keeps a commit
/// through a crash of the process (what crash replay needs) and only an OS crash or power loss can
/// roll back the last commits; the default `FULL` pays an `fsync` per commit, several per run.
/// Production deployments that need power-loss durability use PostgreSQL.
const SQLITE_PRAGMAS: [&str; 3] = [
    "PRAGMA journal_mode = WAL",
    "PRAGMA synchronous = NORMAL",
    "PRAGMA busy_timeout = 5000",
];

/// Postgres: schema changes from replicas take turns, since `CREATE ... IF NOT EXISTS` in parallel
/// sessions races in the catalog (duplicate key on `pg_type`). Held until the transaction ends.
/// `SELECT 1 FROM`: the Any driver cannot decode the function's `void` result.
pub(crate) const SCHEMA_LOCK: &str = "SELECT 1 FROM pg_advisory_xact_lock(4242604020420)";

fn ensure_drivers() {
    INSTALL_DRIVERS.call_once(sqlx::any::install_default_drivers);
}

/// Where a store's statements run.
#[derive(Debug, Clone)]
pub(crate) enum Db {
    Pool(AnyPool),
    /// SQLite writes one transaction at a time, so the store keeps its one connection itself: a
    /// pool pings it and hops through a spawned task around every statement, which costs more
    /// than the statement.
    Sqlite(Arc<tokio::sync::Mutex<AnyConnection>>),
}

/// A connection held for one statement or one transaction.
pub(crate) enum Conn<'a> {
    Pooled(PoolConnection<Any>),
    Sqlite(tokio::sync::MutexGuard<'a, AnyConnection>),
}

impl Deref for Conn<'_> {
    type Target = AnyConnection;

    fn deref(&self) -> &AnyConnection {
        match self {
            Self::Pooled(conn) => conn,
            Self::Sqlite(conn) => conn,
        }
    }
}

impl DerefMut for Conn<'_> {
    fn deref_mut(&mut self) -> &mut AnyConnection {
        match self {
            Self::Pooled(conn) => conn,
            Self::Sqlite(conn) => conn,
        }
    }
}

/// Unified SQLite + PostgreSQL persistence store backed by `sqlx` (`Any` driver).
#[derive(Debug, Clone)]
pub struct SqlStore {
    pub(crate) db: Db,
    pub(crate) is_postgres: bool,
    pub(crate) traces: Arc<TraceQueue>,
}

impl SqlStore {
    /// Connects to a SQLite (`sqlite://...`, `sqlite::memory:`) or PostgreSQL (`postgres://...`) URL
    /// and ensures the Blok schema is initialized idempotently.
    pub async fn connect(database_url: &str) -> Result<Self, BlokError> {
        Self::connect_with_max_connections(database_url, 10).await
    }

    /// Connects with an explicit PostgreSQL pool size limit (SQLite always uses one connection)
    /// and runs idempotent schema initialization.
    pub async fn connect_with_max_connections(
        database_url: &str,
        max_connections: u32,
    ) -> Result<Self, BlokError> {
        ensure_drivers();
        let is_postgres = database_url.starts_with("postgres");
        let db = if is_postgres {
            let pool = AnyPoolOptions::new()
                .max_connections(max_connections)
                .connect(database_url)
                .await
                .map_err(|err| map_sql_err("connect", &err))?;
            Db::Pool(pool)
        } else {
            Db::Sqlite(Arc::new(tokio::sync::Mutex::new(
                open_sqlite(database_url).await?,
            )))
        };
        let store = Self {
            db,
            is_postgres,
            traces: Arc::default(),
        };
        store.migrate().await?;
        Ok(store)
    }

    /// Convenience constructor for an isolated in-memory SQLite database.
    pub async fn in_memory_sqlite() -> Result<Self, BlokError> {
        Self::connect("sqlite::memory:").await
    }

    /// Wraps an already-configured `sqlx::AnyPool` (Dependency Inversion).
    pub fn from_pool(pool: AnyPool) -> Self {
        Self {
            db: Db::Pool(pool),
            is_postgres: false,
            traces: Arc::default(),
        }
    }

    /// Holds a connection for one statement or transaction (SQLite: waits for the previous one).
    pub(crate) async fn conn(&self) -> Result<Conn<'_>, BlokError> {
        match &self.db {
            Db::Pool(pool) => pool
                .acquire()
                .await
                .map(Conn::Pooled)
                .map_err(|err| map_sql_err("acquire", &err)),
            Db::Sqlite(conn) => Ok(Conn::Sqlite(conn.lock().await)),
        }
    }

    /// Runs idempotent DDL statements to create all Blok tables and indices.
    pub async fn migrate(&self) -> Result<(), BlokError> {
        if self.is_postgres {
            return self.migrate_postgres().await;
        }
        for stmt in SCHEMA_STATEMENTS {
            sqlx::query(stmt)
                .execute(&mut *self.conn().await?)
                .await
                .map_err(|err| map_sql_err("migrate", &err))?;
        }
        // Best-effort additive migration for existing SQLite/Postgres DBs created before auth_json existed.
        let _ = sqlx::query("ALTER TABLE blok_runs ADD COLUMN auth_json TEXT")
            .execute(&mut *self.conn().await?)
            .await;
        Ok(())
    }

    /// Replicas booting together race `CREATE ... IF NOT EXISTS` in Postgres' catalog (duplicate
    /// key on `pg_type`), so the schema is created in one transaction that holds an advisory lock.
    async fn migrate_postgres(&self) -> Result<(), BlokError> {
        let err = |err: sqlx::Error| map_sql_err("migrate", &err);
        let mut conn = self.conn().await?;
        let mut tx = conn.begin().await.map_err(err)?;
        sqlx::query(SCHEMA_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        for stmt in SCHEMA_STATEMENTS {
            sqlx::query(stmt).execute(&mut *tx).await.map_err(err)?;
        }
        sqlx::query("ALTER TABLE blok_runs ADD COLUMN IF NOT EXISTS auth_json TEXT")
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        tx.commit().await.map_err(err)
    }

    /// Writes the queued traces, then closes the connection(s) gracefully.
    pub async fn close(self) {
        let _ = TraceStore::flush(&self).await;
        match self.db {
            Db::Pool(pool) => pool.close().await,
            // A clone still alive (a trace write in flight) closes it when dropped.
            Db::Sqlite(conn) => {
                if let Ok(conn) = Arc::try_unwrap(conn) {
                    let _ = conn.into_inner().close().await;
                }
            }
        }
    }
}

async fn open_sqlite(database_url: &str) -> Result<AnyConnection, BlokError> {
    let mut conn = AnyConnection::connect(database_url)
        .await
        .map_err(|err| map_sql_err("connect", &err))?;
    if !database_url.contains(":memory:") {
        for pragma in SQLITE_PRAGMAS {
            sqlx::query(pragma)
                .execute(&mut conn)
                .await
                .map_err(|err| map_sql_err("connect.pragma", &err))?;
        }
    }
    Ok(conn)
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

#[cfg(test)]
mod tests {
    use super::SqlStore;

    async fn pragma(store: &SqlStore, name: &str) -> String {
        sqlx::query_scalar::<_, String>(&format!("SELECT CAST(({name}) AS TEXT)"))
            .fetch_one(&mut *store.conn().await.unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn sqlite_file_store_runs_wal_normal_sync_and_busy_timeout() {
        let path = std::env::temp_dir().join(format!("blok-pragmas-{}.sqlite", std::process::id()));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let store = SqlStore::connect(&url).await.unwrap();
        assert_eq!(
            pragma(&store, "SELECT synchronous FROM pragma_synchronous").await,
            "1",
            "NORMAL"
        );
        assert_eq!(
            pragma(&store, "SELECT timeout FROM pragma_busy_timeout").await,
            "5000"
        );
        assert_eq!(
            pragma(&store, "SELECT journal_mode FROM pragma_journal_mode").await,
            "wal"
        );
        store.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
