//! `SqlStore` connection management, schema bootstrap, and DRY SQL helpers.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Once};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::TraceStore;
use sqlx::any::AnyPoolOptions;
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyConnection, AnyPool, Connection};

use crate::schema::{HOST_MIGRATIONS, HOST_SCOPE, MIGRATIONS_TABLE, Migration};
use crate::shape::Shapes;
use crate::trace::TraceQueue;

static INSTALL_DRIVERS: Once = Once::new();

/// Settings for a SQLite file connection. In WAL mode `synchronous = NORMAL` keeps a commit
/// through a crash of the process (what crash replay needs) and only an OS crash or power loss can
/// roll back the last commits; the default `FULL` pays an `fsync` per commit, several per run.
/// Production deployments that need power-loss durability use PostgreSQL.
/// `busy_timeout` comes first: switching to WAL takes a lock, and without it a second process
/// opening the same file at that moment fails at once with "database is locked".
const SQLITE_PRAGMAS: [&str; 3] = [
    "PRAGMA busy_timeout = 5000",
    "PRAGMA journal_mode = WAL",
    "PRAGMA synchronous = NORMAL",
];

/// Postgres: schema changes from replicas take turns, since `CREATE ... IF NOT EXISTS` in parallel
/// sessions races in the catalog (duplicate key on `pg_type`). Held until the transaction ends.
/// `SELECT 1 FROM`: the Any driver cannot decode the function's `void` result.
pub(crate) const SCHEMA_LOCK: &str = "SELECT 1 FROM pg_advisory_xact_lock(4242604020420)";

fn ensure_drivers() {
    INSTALL_DRIVERS.call_once(sqlx::any::install_default_drivers);
}

/// A pooled connection idle this long is pinged before use: the database or a proxy may have closed it.
const PING_AFTER_IDLE: Duration = Duration::from_mins(1);

/// Pings only a connection that sat idle: pinging every one (sqlx's default) costs a round trip on
/// every `ctx.sql` call. A failed ping drops the connection and the pool hands over another.
fn pool_options(max_connections: u32) -> AnyPoolOptions {
    AnyPoolOptions::new()
        .max_connections(max_connections)
        .test_before_acquire(false)
        .before_acquire(|conn, meta| {
            Box::pin(async move {
                if meta.idle_for >= PING_AFTER_IDLE {
                    conn.ping().await?;
                }
                Ok(true)
            })
        })
}

/// How a project database's `max` read-write connections are shared out: `(nodes, BLOK)`. BLOK's
/// own statements (journal, lease renewals, queues, traces) get a quarter, at least one, in a pool
/// of their own: a node's step transaction holds its connection for as long as the node runs, and
/// with one shared pool a burst of slow steps queued every run's lease renewal behind them until
/// the leases ran out and no run finished (BLOK-56). `None`: one pool for both (`max` below 2).
pub(crate) fn split_pool(max: u32) -> (u32, Option<u32>) {
    if max < 2 {
        return (max, None);
    }
    let host = (max / 4).max(1);
    (max - host, Some(host))
}

/// A lazy Postgres pool whose every transaction is read-only unless a statement turns that off:
/// a guard against a `db.read` node writing by mistake, at no extra round trip per statement.
fn read_only_pool(database_url: &str, max_connections: u32) -> Result<AnyPool, BlokError> {
    pool_options(max_connections)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET default_transaction_read_only = on")
                    .execute(conn)
                    .await
                    .map(drop)
            })
        })
        .connect_lazy(database_url)
        .map_err(|err| map_sql_err("connect", &err))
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
    /// BLOK's own statements: the run journal, leases, queues, idempotency keys, traces. Each holds
    /// its connection for one short statement or transaction.
    pub(crate) db: Db,
    /// Nodes' `ctx.sql` writes and the transactions of steps and `transaction` blocks, which hold
    /// their connection while the node runs. A pool of its own on a Postgres project database, so
    /// a run's journal writes and lease renewals never queue behind a slow step's open
    /// transaction; `None` shares `db`.
    pub(crate) app: Option<Db>,
    pub(crate) is_postgres: bool,
    pub(crate) traces: Arc<TraceQueue>,
    /// Postgres connections that start read-only, for `db.read` nodes; opened on first use.
    pub(crate) read_pool: Option<AnyPool>,
    /// Postgres: what each `ctx.sql` statement returns, so columns `Any` refuses still read.
    pub(crate) shapes: Option<Arc<Shapes>>,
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
        let store = Self::open(database_url, max_connections, true).await?;
        store.migrate().await?;
        Ok(store)
    }

    /// Another Postgres database for `db/query@1` and `db/write@1` (ADR 0032): the same reads,
    /// writes and decoding as the project's, and none of BLOK's tables.
    pub async fn connect_external(
        database_url: &str,
        max_connections: u32,
    ) -> Result<Self, BlokError> {
        if !database_url.starts_with("postgres") {
            return Err(BlokError::new(
                "sql_url_unsupported",
                "Another database is reached by a postgres:// URL.",
                "store.sql",
                ErrorCategory::Configuration,
            ));
        }
        Self::open(database_url, max_connections, false).await
    }

    /// `split`: the project database, whose `max_connections` read-write connections are shared
    /// out between nodes and BLOK's own statements ([`split_pool`]).
    async fn open(
        database_url: &str,
        max_connections: u32,
        split: bool,
    ) -> Result<Self, BlokError> {
        ensure_drivers();
        let is_postgres = database_url.starts_with("postgres");
        let (db, app, read_pool) = if is_postgres {
            let (app_max, host_max) = if split {
                split_pool(max_connections)
            } else {
                (max_connections, None)
            };
            let pool = pool_options(host_max.unwrap_or(app_max))
                .connect(database_url)
                .await
                .map_err(|err| map_sql_err("connect", &err))?;
            let app = match host_max {
                Some(_) => Some(Db::Pool(
                    pool_options(app_max)
                        .connect_lazy(database_url)
                        .map_err(|err| map_sql_err("connect", &err))?,
                )),
                None => None,
            };
            let read_pool = read_only_pool(database_url, max_connections)?;
            (Db::Pool(pool), app, Some(read_pool))
        } else {
            let conn = open_sqlite(database_url).await?;
            (
                Db::Sqlite(Arc::new(tokio::sync::Mutex::new(conn))),
                None,
                None,
            )
        };
        let store = Self {
            db,
            app,
            is_postgres,
            traces: Arc::default(),
            read_pool,
            shapes: is_postgres.then(|| Arc::new(Shapes::new(database_url))),
        };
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
            app: None,
            is_postgres: false,
            traces: Arc::default(),
            read_pool: None,
            shapes: None,
        }
    }

    /// Holds a connection for one of BLOK's own statements or transactions (SQLite: waits for the
    /// previous one).
    pub(crate) async fn conn(&self) -> Result<Conn<'_>, BlokError> {
        Self::conn_of(&self.db).await
    }

    /// Holds a connection of the nodes' pool for one `ctx.sql` statement or list.
    pub(crate) async fn app_conn(&self) -> Result<Conn<'_>, BlokError> {
        Self::conn_of(self.app_db()).await
    }

    /// Where nodes' statements run.
    pub(crate) fn app_db(&self) -> &Db {
        self.app.as_ref().unwrap_or(&self.db)
    }

    async fn conn_of(db: &Db) -> Result<Conn<'_>, BlokError> {
        match db {
            Db::Pool(pool) => pool
                .acquire()
                .await
                .map(Conn::Pooled)
                .map_err(|err| map_sql_err("acquire", &err)),
            Db::Sqlite(conn) => Ok(Conn::Sqlite(conn.lock().await)),
        }
    }

    /// Applies the host migrations this database has not recorded yet, in one transaction.
    ///
    /// Postgres: replicas booting together race `CREATE ... IF NOT EXISTS` in the catalog
    /// (duplicate key on `pg_type`), so the transaction holds the schema lock. SQLite: `BEGIN
    /// IMMEDIATE` takes the write lock up front, so two processes on one file wait on
    /// `busy_timeout` instead of failing a lock upgrade. A recorded version this binary does not
    /// know (a newer blokctl migrated first) is left alone: migrations only add, so older replicas
    /// keep working during a rolling upgrade.
    pub async fn migrate(&self) -> Result<(), BlokError> {
        let err = |err: sqlx::Error| map_sql_err("migrate", &err);
        let mut conn = self.conn().await?;
        let mut tx = self.begin_schema_tx(&mut conn).await?;
        sqlx::query(MIGRATIONS_TABLE)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM blok_schema_migrations WHERE scope = $1")
                .bind(HOST_SCOPE)
                .fetch_all(&mut *tx)
                .await
                .map_err(err)?;
        for migration in HOST_MIGRATIONS {
            if !applied.contains(&migration.version) {
                self.apply(&mut tx, migration).await?;
            }
        }
        tx.commit().await.map_err(err)
    }

    /// A transaction holding the schema lock: Postgres takes [`SCHEMA_LOCK`], SQLite `BEGIN
    /// IMMEDIATE`, so replicas changing the schema take turns.
    pub(crate) async fn begin_schema_tx<'c>(
        &self,
        conn: &'c mut AnyConnection,
    ) -> Result<sqlx::Transaction<'c, Any>, BlokError> {
        let err = |err: sqlx::Error| map_sql_err("migrate.lock", &err);
        if !self.is_postgres {
            return conn.begin_with("BEGIN IMMEDIATE").await.map_err(err);
        }
        let mut tx = conn.begin().await.map_err(err)?;
        sqlx::query(SCHEMA_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        Ok(tx)
    }

    async fn apply(
        &self,
        tx: &mut sqlx::Transaction<'_, Any>,
        migration: &Migration,
    ) -> Result<(), BlokError> {
        let err = |err: sqlx::Error| map_sql_err("migrate", &err);
        for stmt in migration.statements {
            sqlx::query(*stmt).execute(&mut **tx).await.map_err(err)?;
        }
        if migration.version == 1 {
            // Databases created before 2026-12-10 lack auth_json; SQLite has no ADD COLUMN IF NOT
            // EXISTS, and a failed statement there leaves the transaction usable.
            if self.is_postgres {
                sqlx::query("ALTER TABLE blok_runs ADD COLUMN IF NOT EXISTS auth_json TEXT")
                    .execute(&mut **tx)
                    .await
                    .map_err(err)?;
            } else {
                let _ = sqlx::query("ALTER TABLE blok_runs ADD COLUMN auth_json TEXT")
                    .execute(&mut **tx)
                    .await;
            }
        }
        sqlx::query(
            "INSERT INTO blok_schema_migrations (scope, version, name, applied_at_ms)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(HOST_SCOPE)
        .bind(migration.version)
        .bind(migration.name)
        .bind(to_i64(now_ms()))
        .execute(&mut **tx)
        .await
        .map_err(err)?;
        Ok(())
    }

    /// Writes the queued traces, then closes the connection(s) gracefully.
    pub async fn close(self) {
        let _ = TraceStore::flush(&self).await;
        if let Some(Db::Pool(app)) = &self.app {
            app.close().await;
        }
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
            run_pragma(&mut conn, pragma).await?;
        }
    }
    Ok(conn)
}

/// Switching a new file to WAL needs an exclusive lock, and SQLite answers "database is locked"
/// (code 5) at once, without the busy handler, when waiting could deadlock with another
/// connection; so a busy pragma is retried for as long as `busy_timeout` would wait.
async fn run_pragma(conn: &mut AnyConnection, pragma: &'static str) -> Result<(), BlokError> {
    let mut waited_ms = 0;
    loop {
        match sqlx::query(pragma).execute(&mut *conn).await {
            Ok(_) => return Ok(()),
            Err(err) if waited_ms < 5000 && is_sqlite_busy(&err) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                waited_ms += 20;
            }
            Err(err) => return Err(map_sql_err("connect.pragma", &err)),
        }
    }
}

fn is_sqlite_busy(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == "5")
}

/// Milliseconds since the Unix epoch (0 if the clock is before it).
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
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
        sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(({name}) AS TEXT)"
        )))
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
