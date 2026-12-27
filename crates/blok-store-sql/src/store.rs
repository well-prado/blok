//! `SqlStore` connection management, schema bootstrap, and DRY SQL helpers.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{KvDeliver, TraceStore, freeze, rest};
use sqlx::any::AnyPoolOptions;
use sqlx::pool::PoolConnection;
use sqlx::postgres::PgConnection;
use sqlx::{Any, AnyConnection, AnyPool, Connection};
use sqlx_core::transaction::TransactionManager;

use crate::gateway::Manager;
use crate::kv_notes::KvNotes;
use crate::pause_news::PauseNews;
use crate::schema::{HOST_MIGRATIONS, HOST_SCOPE, MIGRATIONS_TABLE, Migration};
use crate::seal::JournalSeal;
use crate::shape::Shapes;
use crate::trace::TraceQueue;
use crate::wake_send::{HOST_SENDS, WakeSender};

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

/// The newest host migration Studio's routes read or write: its record of actions and its requests
/// to the app's processes.
const STUDIO_READS_FROM: i64 = 40;

fn ensure_drivers() {
    INSTALL_DRIVERS.call_once(sqlx::any::install_default_drivers);
}

/// A pooled connection idle this long is pinged before use: the database or a proxy may have closed it.
const PING_AFTER_IDLE: Duration = Duration::from_mins(1);

/// One try of [`SqlStore::wait_until_reachable`], and the pause before the next.
const REACH_TRY: Duration = Duration::from_secs(5);
const REACH_PAUSE: Duration = Duration::from_secs(1);

/// Pings only a connection that sat idle: pinging every one (sqlx's default) costs a round trip on
/// every `ctx.sql` call. A failed ping drops the connection and the pool hands over another. One
/// opened before the process was frozen is dropped unasked: `idle_for` counts by a clock that may
/// stand still meanwhile, and a ping to a peer that is gone may never answer (BLOK-241).
fn pool_options(max_connections: u32) -> AnyPoolOptions {
    AnyPoolOptions::new()
        .max_connections(max_connections)
        .test_before_acquire(false)
        .before_acquire(|conn, meta| {
            Box::pin(async move {
                if freeze().is_stale(meta.age) {
                    return Ok(false);
                }
                if meta.idle_for >= PING_AFTER_IDLE {
                    sqlx::query("SELECT 1").execute(&mut *conn).await?;
                } else {
                    // No round trip: finds out what the server already closed (a restart).
                    conn.ping().await?;
                }
                Ok(true)
            })
        })
}

/// Connections of the pool for BLOK's own statements (journal, lease renewals, queues, traces)
/// next to a project database's `max` for nodes: half of it, at least one, since a request that writes once
/// makes about as many journal statements as its own (BLOK-218). A node's step
/// transaction holds its connection for as long as the node runs, and with one shared pool a burst
/// of slow steps queued every run's lease renewal behind them until the leases ran out and no run
/// finished (BLOK-56). BLOK's statements each hold a connection for milliseconds.
///
/// Workers need more: each queue slot claims, journals and acknowledges its own job, and eight of
/// them behind 2 connections ran at half their speed (CLOUD-5). `workers`, how many of them run
/// statements at once, raises it to one each, never past `max`.
pub(crate) fn host_pool_size(max: u32, workers: u32) -> u32 {
    (max / 2).max(workers.min(max)).max(1)
}

/// A process that shows many projects has few connections to each, and what is behind a table is its
/// owner's doing: no statement keeps one for longer.
const LOOKS_FOR: &str = "SET statement_timeout = '15s'";
/// About what the answers of one of its statements take once read, in bytes. The driver counts it
/// as they arrive, and puts [`TOO_LARGE_VALUE`] in place of a value over 1 MB.
const LOOKS_AT: usize = 48 * 1024 * 1024;
/// The error of a statement that answered more.
pub const ANSWER_TOO_LARGE: &str = "answer_too_large";

/// [`pool_options`] of the project database, where this process announces the work it commits
/// itself (BLOK-298) instead of the triggers.
fn project_pool_options(max_connections: u32, looks: bool) -> AnyPoolOptions {
    pool_options(max_connections).after_connect(move |conn, _| {
        Box::pin(async move {
            if looks {
                sqlx::query(LOOKS_FOR).execute(&mut *conn).await?;
            }
            sqlx::query(HOST_SENDS).execute(conn).await.map(drop)
        })
    })
}

/// A lazy Postgres pool whose every transaction is read-only unless a statement turns that off:
/// a guard against a `db.read` node writing by mistake, at no extra round trip per statement.
fn read_only_pool(
    database_url: &str,
    max_connections: u32,
    looks: bool,
) -> Result<AnyPool, BlokError> {
    pool_options(max_connections)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                if looks {
                    sqlx::query(LOOKS_FOR).execute(&mut *conn).await?;
                }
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

/// This replica's realtime subscribers, once there are any to tell.
#[derive(Default)]
pub(crate) struct Channels(pub(crate) OnceLock<Arc<dyn KvDeliver>>);

impl std::fmt::Debug for Channels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Channels")
            .field(&self.0.get().is_some())
            .finish()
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
    /// The key the run journal is sealed under, when it is (CORE-11).
    pub(crate) seal: Option<Arc<JournalSeal>>,
    /// `blok_dispatch` is known to have statistics ([`crate::dispatch_ranked::expire`]).
    pub(crate) dispatch_analyzed: Arc<AtomicBool>,
    /// This replica's realtime subscribers, once [`crate::SqlKv`] runs on this store.
    pub(crate) channels: Arc<Channels>,
    /// Announces committed work to the other replicas of a Postgres project database.
    pub(crate) wakes: Option<Arc<WakeSender>>,
    /// What [`crate::SqlKv`] has yet to tell the other replicas.
    pub(crate) kv_notes: Arc<KvNotes>,
    /// What this replica heard of workflows paused and resumed.
    pub(crate) pause_news: Arc<PauseNews>,
}

impl SqlStore {
    /// Hands a message to this replica's realtime subscribers.
    pub(crate) fn deliver(&self, channel: &str, payload: serde_json::Value) {
        if let Some(hub) = self.channels.0.get() {
            hub.deliver(channel, payload);
        }
    }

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
        Self::connect_for_workers(database_url, max_connections, 0).await
    }

    /// As [`Self::connect_with_max_connections`], for a process whose workers (queue slots, stream
    /// partitions, the run claimer) run up to `workers` of BLOK's own statements at once: on
    /// Postgres they get up to a connection each, at most `max_connections`.
    pub async fn connect_for_workers(
        database_url: &str,
        max_connections: u32,
        workers: u32,
    ) -> Result<Self, BlokError> {
        let host = host_pool_size(max_connections, workers);
        let store = Self::open(database_url, max_connections, Some(host)).await?;
        store.migrate().await?;
        Ok(store)
    }

    /// Connects to the database of an app this process only shows, and changes nothing of its
    /// schema, which is of the BLOK that app runs: `studio_app_too_old` when it is older than what
    /// Studio reads. `host_max` connections at most, and as many again for its queries.
    pub async fn connect_to_look(database_url: &str, host_max: u32) -> Result<Self, BlokError> {
        let mut url = database_url.to_owned();
        if url.starts_with("postgres") {
            url.push(if url.contains('?') { '&' } else { '?' });
            let _ = write!(url, "answer-max={LOOKS_AT}");
        }
        let store = Self::open_as(&url, host_max, Some(host_max), true).await?;
        if store.applied().await?.contains(&STUDIO_READS_FROM) {
            return Ok(store);
        }
        Err(BlokError::new(
            "studio_app_too_old",
            "This app runs on a BLOK that keeps less than Studio shows. Publish it again on a newer one.",
            "store",
            ErrorCategory::Conflict,
        ))
    }

    /// The host migrations this database has; none where BLOK never ran.
    async fn applied(&self) -> Result<Vec<i64>, BlokError> {
        let err = |err: sqlx::Error| map_sql_err("migrations", &err);
        let there = if self.is_postgres {
            "SELECT CAST(COUNT(*) AS BIGINT) FROM information_schema.tables
             WHERE table_schema = current_schema() AND table_name = 'blok_schema_migrations'"
        } else {
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'blok_schema_migrations'"
        };
        let mut conn = self.conn().await?;
        let tables: i64 = sqlx::query_scalar(there)
            .fetch_one(&mut *conn)
            .await
            .map_err(err)?;
        if tables == 0 {
            return Ok(Vec::new());
        }
        sqlx::query_scalar("SELECT version FROM blok_schema_migrations WHERE scope = $1")
            .bind(HOST_SCOPE)
            .fetch_all(&mut *conn)
            .await
            .map_err(err)
    }

    /// Waits up to `patience` for a PostgreSQL server that is still starting (one that sleeps with
    /// its app takes a minute or more): tries a connection of its own until one opens. Returns the
    /// reason at once when another try cannot help (a refused password, an unknown database), and
    /// the last one when `patience` ends. Returns immediately for SQLite.
    pub async fn wait_until_reachable(
        database_url: &str,
        patience: Duration,
    ) -> Result<(), BlokError> {
        if !database_url.starts_with("postgres") {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + patience;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            crate::reach::knock(database_url, left).await;
            let tried = tokio::time::timeout(REACH_TRY, PgConnection::connect(database_url)).await;
            let err = match tried {
                Ok(Ok(conn)) => {
                    let _ = conn.close().await;
                    return Ok(());
                }
                Ok(Err(err)) => err,
                // The server's address swallows the packets while it is stopped.
                Err(_) => sqlx::Error::PoolTimedOut,
            };
            if !is_passing(&err) || tokio::time::Instant::now() + REACH_PAUSE >= deadline {
                return Err(map_sql_err("connect", &err));
            }
            tokio::time::sleep(REACH_PAUSE).await;
        }
    }

    /// What a statement of a queue's own bookkeeping ends with so its commit does not wait for the
    /// disk (CLOUD-5): a job's claim, its run's row and its acknowledgement. On Postgres a commit
    /// that waits (a step's `started` event, a step's or a run's end) flushes every commit
    /// before it, so nothing a job did outlives them. Lost alone in a crash of the database
    /// (its last fraction of a second), a claim or a run's row leaves a job no step with effects
    /// started, and an acknowledgement a finished run, which the job's next delivery replays.
    pub(crate) fn no_flush(&self) -> &'static str {
        if self.is_postgres {
            "set_config('synchronous_commit', 'off', true)"
        } else {
            "NULL"
        }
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
        Self::open(database_url, max_connections, None).await
    }

    /// A database of BLOK's that is not a project's, without the host schema: its owner makes its
    /// own tables.
    pub(crate) async fn connect_plain(
        database_url: &str,
        max_connections: u32,
    ) -> Result<Self, BlokError> {
        Self::open(database_url, max_connections, None).await
    }

    /// `host_max`: the project database, where BLOK's own statements get a pool of their own of
    /// this many connections ([`host_pool_size`]) beside the nodes' `max_connections`.
    async fn open(
        database_url: &str,
        max_connections: u32,
        host_max: Option<u32>,
    ) -> Result<Self, BlokError> {
        Self::open_as(database_url, max_connections, host_max, false).await
    }

    async fn open_as(
        database_url: &str,
        max_connections: u32,
        host_max: Option<u32>,
        looks: bool,
    ) -> Result<Self, BlokError> {
        ensure_drivers();
        let is_postgres = database_url.starts_with("postgres");
        let (db, app, read_pool) = if is_postgres {
            crate::reach::knock(database_url, crate::reach::KNOCK_FOR).await;
            let options = match host_max {
                Some(max) => project_pool_options(max, looks),
                None => pool_options(max_connections),
            };
            let pool = options
                .connect(database_url)
                .await
                .map_err(|err| map_sql_err("connect", &err))?;
            let app = match host_max {
                Some(_) => Some(Db::Pool(
                    project_pool_options(max_connections, looks)
                        .connect_lazy(database_url)
                        .map_err(|err| map_sql_err("connect", &err))?,
                )),
                None => None,
            };
            let read_pool = read_only_pool(database_url, max_connections, looks)?;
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
            seal: None,
            dispatch_analyzed: Arc::default(),
            channels: Arc::default(),
            wakes: (is_postgres && host_max.is_some()).then(Arc::default),
            kv_notes: Arc::default(),
            pause_news: Arc::default(),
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
            seal: None,
            dispatch_analyzed: Arc::default(),
            channels: Arc::default(),
            wakes: None,
            kv_notes: Arc::default(),
            pause_news: Arc::default(),
        }
    }

    pub(crate) fn seal(&self) -> Option<&JournalSeal> {
        self.seal.as_deref()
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

    pub(crate) async fn conn_of(db: &Db) -> Result<Conn<'_>, BlokError> {
        freeze().open().await;
        rest().used();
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
        let dialect = if self.is_postgres {
            migration.postgres
        } else {
            migration.sqlite()
        };
        for stmt in dialect {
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

    /// Closes the Postgres connections nothing uses, before the process is frozen; the pools open
    /// new ones when asked. Returns how many are still in use.
    pub async fn close_idle(&self) -> usize {
        if let Some(shapes) = &self.shapes {
            shapes.disconnect().await;
        }
        let of = |db: &Db| match db {
            Db::Pool(pool) => Some(pool.clone()),
            Db::Sqlite(_) => None,
        };
        let pools = [
            of(&self.db),
            self.app.as_ref().and_then(of),
            self.read_pool.clone(),
        ];
        let mut in_use = 0;
        for pool in pools.into_iter().flatten() {
            while let Some(conn) = pool.try_acquire() {
                let _ = tokio::time::timeout(REACH_TRY, conn.close()).await;
            }
            in_use += pool.size() as usize;
        }
        in_use
    }

    /// Writes the queued traces, then closes the connection(s) gracefully.
    pub async fn close(self) {
        let _ = TraceStore::flush(&self).await;
        if let Some(wakes) = &self.wakes {
            wakes.finish().await;
        }
        self.kv_notes.finish().await;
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

/// A `sqlite:` URL whose path starts with a Windows drive (`sqlite://C:\\app\\dev.sqlite`), in the
/// form a URL parser accepts (`sqlite:C:/app/dev.sqlite`): after `//` it reads `C:` as a host and
/// a port. Any other URL is returned as it is.
pub(crate) fn sqlite_file_url(url: &str) -> Cow<'_, str> {
    let Some(rest) = url.strip_prefix("sqlite:") else {
        return Cow::Borrowed(url);
    };
    let path = rest.trim_start_matches('/');
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let mut start = path.chars();
    let drive = start.next().is_some_and(|c| c.is_ascii_alphabetic())
        && start.next() == Some(':')
        && matches!(start.next(), Some('/' | '\\'));
    if !drive {
        return Cow::Borrowed(url);
    }
    let (file, query) = path
        .split_once('?')
        .map_or((path, String::new()), |(f, q)| (f, format!("?{q}")));
    Cow::Owned(format!("sqlite:{}{query}", file.replace('\\', "/")))
}

async fn open_sqlite(database_url: &str) -> Result<AnyConnection, BlokError> {
    let mut conn = AnyConnection::connect(&sqlite_file_url(database_url))
        .await
        .map_err(|err| map_sql_err("connect", &err))?;
    if !database_url.contains(":memory:") {
        for pragma in SQLITE_PRAGMAS {
            run_pragma(&mut conn, pragma).await?;
        }
    }
    Ok(conn)
}

/// Begins a transaction that writes after it has read. On SQLite the write lock comes up front: a
/// read that turns into a write while another connection writes fails at once, "database is
/// locked", without waiting `busy_timeout` (BLOK-552). Inside a transaction it is a savepoint.
pub(crate) async fn begin_write(
    conn: &mut sqlx::AnyConnection,
    is_postgres: bool,
) -> Result<sqlx::Transaction<'_, sqlx::Any>, sqlx::Error> {
    if is_postgres || Manager::get_transaction_depth(conn) > 0 {
        return conn.begin().await;
    }
    conn.begin_with("BEGIN IMMEDIATE").await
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

pub(crate) fn is_sqlite_busy(err: &sqlx::Error) -> bool {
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
    if matches!(err, sqlx::Error::Protocol(why) if why.starts_with("answer too large")) {
        let message = "The database answered more than can be shown at once.";
        let category = ErrorCategory::Conflict;
        return BlokError::new(ANSWER_TOO_LARGE, message, "store.sql", category);
    }
    BlokError::new(
        "store_sql_error",
        format!("SQL store operation \"{op}\" failed: {err}"),
        "store.sql",
        ErrorCategory::Dependency,
    )
    .with_retryable(is_passing(err))
}

/// Postgres: `lock_not_available`, past `lock_timeout`.
pub(crate) const LOCK_TIMED_OUT: &str = "55P03";

/// Whether another transaction was in the way of a statement that is fine by itself: it held a
/// lock for longer than this connection waits, or the two were a deadlock.
pub(crate) fn is_contended(err: &sqlx::Error) -> bool {
    let code = err
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code);
    code.is_some_and(|code| [LOCK_TIMED_OUT, "40P01"].contains(&code.as_ref()))
}

/// Whether `err` may pass on another try: the database was unreachable, busy, out of resources,
/// or chose this transaction as a deadlock or serialization victim. A statement the database
/// refuses (bad syntax, an unknown column or type, a value it cannot read) fails the same way on
/// every try, so a durable run must not repeat it (BLOK-173).
pub(crate) fn is_passing(err: &sqlx::Error) -> bool {
    use sqlx::Error as E;
    match err {
        E::Database(db) => db.code().is_none_or(|code| passing_code(&code)),
        _ => matches!(
            err,
            E::Io(_)
                | E::Tls(_)
                | E::Protocol(_)
                | E::PoolTimedOut
                | E::PoolClosed
                | E::WorkerCrashed
                | E::BeginFailed
        ),
    }
}

/// A Postgres SQLSTATE in a passing class (08 connection, 40 transaction rollback, 53 resources,
/// 57 operator intervention, 58 system) or a lock another transaction held for too long, or a
/// SQLite primary result code that is (BUSY, LOCKED, IOERR, FULL, CANTOPEN, PROTOCOL). A SQLSTATE
/// has five characters; a SQLite code at most four.
fn passing_code(code: &str) -> bool {
    if code == LOCK_TIMED_OUT {
        return true;
    }
    if code.len() != 5 {
        return code
            .parse::<u32>()
            .is_ok_and(|sqlite| matches!(sqlite & 0xff, 5 | 6 | 10 | 13 | 14 | 15));
    }
    ["08", "40", "53", "57", "58"]
        .iter()
        .any(|class| code.starts_with(class))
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
    use super::{SqlStore, is_passing, passing_code};

    /// BLOK-173: a statement the database refuses fails every try alike, so it is not retried;
    /// an outage, a busy database or a deadlock victim is.
    #[test]
    fn a_windows_drive_is_the_path_of_a_sqlite_url_not_its_host() {
        for (url, expected) in [
            (
                r"sqlite://C:\app\.blok\dev.sqlite?mode=rwc",
                "sqlite:C:/app/.blok/dev.sqlite?mode=rwc",
            ),
            ("sqlite:///C:/app/x.db", "sqlite:C:/app/x.db"),
            (r"sqlite://\\?\D:\a b\x.db", "sqlite:D:/a b/x.db"),
            (
                "sqlite:///var/app/x.db?mode=rwc",
                "sqlite:///var/app/x.db?mode=rwc",
            ),
            ("sqlite::memory:", "sqlite::memory:"),
            ("sqlite://c:x.db", "sqlite://c:x.db"),
        ] {
            assert_eq!(super::sqlite_file_url(url), expected);
        }
    }

    #[tokio::test]
    async fn only_passing_sql_failures_are_retryable() {
        let store = SqlStore::connect("sqlite::memory:").await.unwrap();
        let refused = sqlx::query("SELEC 1")
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap_err();
        assert!(!is_passing(&refused), "{refused}");
        assert!(!super::map_sql_err("x", &refused).retryable);
        assert!(is_passing(&sqlx::Error::PoolTimedOut));
        assert!(super::map_sql_err("acquire", &sqlx::Error::PoolTimedOut).retryable);
        assert!(!is_passing(&sqlx::Error::RowNotFound));
        for code in [
            "08006", "55P03", "40001", "40P01", "53300", "57P01", "5", "517", "6",
        ] {
            assert!(passing_code(code), "{code}");
        }
        for code in ["42601", "42P01", "42703", "22P02", "23505", "1", "19"] {
            assert!(!passing_code(code), "{code}");
        }
    }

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
