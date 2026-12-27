//! `SqlGateway` over `SqlStore`: the project database lent to nodes that declare `effects: ["db"]`
//! (ADR 0020), or read-only to `db.read` nodes. Statements run on the nodes' pool of the store, the
//! same database as the run journal, so a `transaction` block's journal writes commit with its own
//! (ADR 0027).

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, PoisonError};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{
    BlockJournal, CODE_SQL_CONSTRAINT_FAILED, CODE_SQL_EXPECT_FAILED, CODE_SQL_INVALID_VALUE,
    Fence, SqlGateway, SqlResult, SqlStatement, SqlTransaction, freeze, lost_answer, rest,
};
use futures::TryStreamExt;
use serde_json::{Map, Value, json};
use sqlx::AssertSqlSafe;
use sqlx::any::{AnyArguments, AnyRow, AnyTypeInfoKind};
use sqlx::pool::PoolConnection;
use sqlx::query::Query;
use sqlx::{
    Any, AnyConnection, Column, Connection, Database, Either, Executor, Row, SqlStr, ValueRef,
};
use sqlx_core::transaction::TransactionManager;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::journal::{
    insert_block_marker, insert_event, insert_steps, insert_undo, step_rows, undo_json,
};
use crate::kv::{EVERYONE, KV_CHANNEL, publish_note};
use crate::seal::JournalSeal;
use crate::shape::{Shapes, Wrapped};
use crate::store::{Channels, Db, SCHEMA_LOCK, SqlStore, begin_write, map_sql_err};
use crate::wake_send::{Queued, queued_by};

pub(crate) type Manager = <Any as Database>::TransactionManager;

#[async_trait]
impl SqlGateway for SqlStore {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let mut conn = self.app_conn().await?;
        let results = run_all(
            &mut conn,
            statements,
            (self.is_postgres, true),
            self.shapes.as_deref(),
        )
        .await?;
        self.announce_all(queued_by(statements));
        Ok(results)
    }

    async fn run_unflushed(&self, statement: &SqlStatement) -> Result<SqlResult, BlokError> {
        let mut statement = statement.clone();
        if self.is_postgres {
            statement.sql = format!("{}, {} AS no_flush", statement.sql, self.no_flush());
        }
        let mut done = self.run(&[statement]).await?;
        Ok(done.pop().unwrap_or_default())
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        if let Some(pool) = &self.read_pool {
            freeze().open().await;
            rest().used();
            let mut conn = pool
                .acquire()
                .await
                .map_err(|e| map_sql_err("acquire", &e))?;
            return run_all(&mut conn, statements, (true, false), self.shapes.as_deref()).await;
        }
        // A Postgres store always has the read pool; only a `from_pool` store lands here.
        let Db::Sqlite(conn) = &self.db else {
            return Err(BlokError::new(
                "sql_read_unavailable",
                "This SQL store has no read-only connections for db.read nodes.",
                "store.sql",
                ErrorCategory::Internal,
            ));
        };
        // Its own task, so a caller that gives up mid-read never leaves the shared connection read-only.
        let (conn, statements) = (Arc::clone(conn), statements.to_vec());
        tokio::spawn(async move {
            let mut conn = conn.lock().await;
            read_sqlite(&mut conn, &statements).await
        })
        .await
        .map_err(|e| read_failed(&e))?
    }

    async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
        Ok(Arc::new(StoreTx {
            db: self.app_db().clone(),
            store: self.clone(),
            queued: std::sync::Mutex::default(),
            conn: Arc::new(Mutex::new(Slot::Idle)),
            is_postgres: self.is_postgres,
            shapes: self.shapes.clone(),
            seal: self.seal.clone(),
            channels: Arc::clone(&self.channels),
            unsent: std::sync::Mutex::default(),
        }))
    }

    async fn publish(&self, channel: &str, payload: &Value) -> Result<(), BlokError> {
        if !self.is_postgres {
            self.deliver(channel, payload.clone());
            return Ok(());
        }
        notify(&mut *self.app_conn().await?, channel, payload).await
    }
}

/// `NOTIFY`s every replica, this one included, of a message: at once, or when the connection's
/// transaction commits.
async fn notify(conn: &mut AnyConnection, channel: &str, payload: &Value) -> Result<(), BlokError> {
    let note = publish_note(conn, EVERYONE, channel, payload)
        .await
        .map_err(|e| map_sql_err("publish", &e))?;
    sqlx::query("SELECT 1 FROM pg_notify($1, $2)")
        .bind(KV_CHANNEL)
        .bind(note)
        .execute(conn)
        .await
        .map_err(|e| map_sql_err("publish", &e))?;
    Ok(())
}

fn read_failed(e: &tokio::task::JoinError) -> BlokError {
    BlokError::new(
        "sql_read_failed",
        e.to_string(),
        "store.sql",
        ErrorCategory::Internal,
    )
}

/// SQLite: `statements` with every write refused, inside or outside a transaction.
async fn read_sqlite(
    conn: &mut AnyConnection,
    statements: &[SqlStatement],
) -> Result<Vec<SqlResult>, BlokError> {
    query_only(conn, true).await?;
    let results = run_all(conn, statements, (false, false), None).await;
    query_only(conn, false).await?;
    results
}

/// The connection a transaction block holds from its start to its end.
enum Held {
    Pooled(PoolConnection<Any>),
    Sqlite(OwnedMutexGuard<AnyConnection>),
}

impl Deref for Held {
    type Target = AnyConnection;

    fn deref(&self) -> &AnyConnection {
        match self {
            Self::Pooled(conn) => conn,
            Self::Sqlite(conn) => conn,
        }
    }
}

impl DerefMut for Held {
    fn deref_mut(&mut self) -> &mut AnyConnection {
        match self {
            Self::Pooled(conn) => conn,
            Self::Sqlite(conn) => conn,
        }
    }
}

impl Drop for Held {
    /// A block abandoned mid-way (its run was cancelled) rolls back before anyone else gets the
    /// connection, as sqlx's own `Transaction` does on drop.
    fn drop(&mut self) {
        if Manager::get_transaction_depth(self) > 0 {
            Manager::start_rollback(self);
        }
    }
}

/// A `transaction` block's transaction (ADR 0027), or a lone step's. It takes a connection at its
/// first list, not before, and each list runs in a savepoint, so a failed list leaves the
/// transaction usable on Postgres as on SQLite.
struct StoreTx {
    db: Db,
    store: SqlStore,
    /// The work its lists queued, announced once it is committed.
    queued: std::sync::Mutex<Queued>,
    conn: Arc<Mutex<Slot>>,
    is_postgres: bool,
    shapes: Option<Arc<Shapes>>,
    /// Seals the block's journal rows, as the store seals its own.
    seal: Option<Arc<JournalSeal>>,
    channels: Arc<Channels>,
    /// SQLite, which has no `NOTIFY`: what the commit sends to this process's subscribers.
    unsent: std::sync::Mutex<Vec<(String, Value)>>,
}

impl StoreTx {
    fn send_unsent(&self) {
        let unsent = std::mem::take(
            &mut *self
                .unsent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if let Some(hub) = self.channels.0.get() {
            for (channel, payload) in unsent {
                hub.deliver(&channel, payload);
            }
        }
    }
}

enum Slot {
    /// No list ran yet: no connection held.
    Idle,
    Open(Held),
    /// Committed or rolled back: a late list gets `transaction_closed`.
    Closed,
}

/// Takes a connection and begins. On SQLite the write lock comes up front: a lock upgrade
/// mid-block could fail with "busy".
async fn start(db: &Db) -> Result<Held, BlokError> {
    freeze().open().await;
    rest().used();
    let conn = match db {
        Db::Pool(pool) => return start_pooled(pool).await,
        Db::Sqlite(conn) => Arc::clone(conn).lock_owned().await,
    };
    let mut conn = Held::Sqlite(conn);
    Manager::begin(&mut conn, Some(SqlStr::from_static("BEGIN IMMEDIATE")))
        .await
        .map_err(|e| map_sql_err("transaction.begin", &e))?;
    Ok(conn)
}

/// Takes a pooled connection and begins. A connection the database closed while it sat in the
/// pool (a restart, a failover, a proxy's idle timeout) fails at `BEGIN`, before any statement
/// ran, so it is closed and the next one tried: up to every connection the pool holds plus a
/// fresh one. Without this, each stale connection of the nodes' own pool (BLOK-56) failed one
/// step with `sql_error` after a database restart.
async fn start_pooled(pool: &sqlx::AnyPool) -> Result<Held, BlokError> {
    let tries = pool.options().get_max_connections().saturating_add(1);
    let mut lost = None;
    for _ in 0..tries {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|e| map_sql_err("acquire", &e))?;
        match Manager::begin(&mut *conn, None).await {
            Ok(()) => return Ok(Held::Pooled(conn)),
            Err(err) if is_lost_connection(&err) => {
                conn.close_on_drop();
                lost = Some(err);
            }
            Err(err) => return Err(map_sql_err("transaction.begin", &err)),
        }
    }
    let err = lost.unwrap_or(sqlx::Error::PoolTimedOut);
    Err(map_sql_err("transaction.begin", &err))
}

/// True when the connection itself is gone, not the statement refused: a socket error, a broken
/// protocol stream, or Postgres ending the session (`57P01` admin shutdown, `57P02` crash
/// shutdown, `57P03` cannot connect now).
fn is_lost_connection(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Io(_) | sqlx::Error::Protocol(_) => true,
        sqlx::Error::Database(db) => db
            .code()
            .is_some_and(|code| matches!(code.as_ref(), "57P01" | "57P02" | "57P03")),
        _ => false,
    }
}

/// The transaction's connection, begun at its first use.
async fn open<'a>(db: &Db, slot: &'a mut Slot) -> Result<&'a mut Held, BlokError> {
    if matches!(slot, Slot::Idle) {
        *slot = Slot::Open(start(db).await?);
    }
    match slot {
        Slot::Open(conn) => Ok(conn),
        Slot::Idle | Slot::Closed => Err(closed()),
    }
}

fn closed() -> BlokError {
    BlokError::new(
        "transaction_closed",
        "The transaction block already ended.",
        "store.sql",
        ErrorCategory::Conflict,
    )
    .with_retryable(false)
}

#[async_trait]
impl SqlTransaction for StoreTx {
    async fn run(
        &self,
        statements: &[SqlStatement],
        read_only: bool,
    ) -> Result<Vec<SqlResult>, BlokError> {
        if !read_only {
            let mut slot = self.conn.lock().await;
            let conn = open(&self.db, &mut slot).await?;
            let results = run_all(
                conn,
                statements,
                (self.is_postgres, true),
                self.shapes.as_deref(),
            )
            .await?;
            let mut queued = self.queued.lock().unwrap_or_else(PoisonError::into_inner);
            queued.add(queued_by(statements));
            return Ok(results);
        }
        if self.is_postgres {
            let mut slot = self.conn.lock().await;
            let conn = open(&self.db, &mut slot).await?;
            return read_postgres(conn, statements, self.shapes.as_deref()).await;
        }
        // Its own task, so a caller that gives up mid-read never leaves the block read-only.
        let (db, conn) = (self.db.clone(), Arc::clone(&self.conn));
        let statements = statements.to_vec();
        tokio::spawn(async move {
            let mut slot = conn.lock().await;
            read_sqlite(open(&db, &mut slot).await?, &statements).await
        })
        .await
        .map_err(|e| read_failed(&e))?
    }

    async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
        let mut slot = self.conn.lock().await;
        if journal.is_none() && matches!(*slot, Slot::Idle) {
            *slot = Slot::Closed;
            self.send_unsent();
            return Ok(());
        }
        open(&self.db, &mut slot).await?;
        let Slot::Open(mut conn) = std::mem::replace(&mut *slot, Slot::Closed) else {
            return Err(closed());
        };
        if let Some((fence, held)) = journal {
            write_journal(&mut conn, self, fence, held).await?;
        }
        Manager::commit(&mut conn)
            .await
            .map_err(|e| answered(&e, map_sql_err("transaction.commit", &e)))?;
        let queued = {
            let mut queued = self.queued.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *queued)
        };
        self.store.announce_all(queued);
        self.send_unsent();
        Ok(())
    }

    async fn publish(&self, channel: &str, payload: &Value) -> Result<(), BlokError> {
        if self.is_postgres {
            let mut slot = self.conn.lock().await;
            return notify(open(&self.db, &mut slot).await?, channel, payload).await;
        }
        self.unsent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((channel.to_owned(), payload.clone()));
        Ok(())
    }

    async fn rollback(&self) -> Result<(), BlokError> {
        let slot = std::mem::replace(&mut *self.conn.lock().await, Slot::Closed);
        let Slot::Open(mut conn) = slot else {
            return Ok(());
        };
        Manager::rollback(&mut conn)
            .await
            .map_err(|e| map_sql_err("transaction.rollback", &e))
    }
}

/// Postgres: `statements` in a savepoint that refuses writes, rolled back after (which also
/// undoes `SET LOCAL`), so the block's transaction stays writable.
async fn read_postgres(
    conn: &mut AnyConnection,
    statements: &[SqlStatement],
    shapes: Option<&Shapes>,
) -> Result<Vec<SqlResult>, BlokError> {
    let mut savepoint = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("sql.begin", &e))?;
    sqlx::query("SET LOCAL transaction_read_only = on")
        .execute(&mut *savepoint)
        .await
        .map_err(|e| map_sql_err("sql.read", &e))?;
    let results = run_all(&mut savepoint, statements, (true, false), shapes).await;
    savepoint
        .rollback()
        .await
        .map_err(|e| map_sql_err("sql.read", &e))?;
    results
}

/// The block's journal writes, inside its transaction: the marker first, so a block an earlier
/// holder already committed rolls back here.
async fn write_journal(
    conn: &mut AnyConnection,
    tx: &StoreTx,
    fence: &Fence,
    held: &BlockJournal,
) -> Result<(), BlokError> {
    let seal = tx.seal.as_deref();
    insert_block_marker(conn, seal, fence, &held.marker).await?;
    let rows = step_rows(seal, &fence.run_id, &held.steps)?;
    for chunk in rows.chunks(1000) {
        insert_steps(conn, fence, chunk, None, false).await?;
    }
    for (key, payload) in &held.undos {
        let undo = (key.as_str(), undo_json(seal, &fence.run_id, key, payload)?);
        insert_undo(conn, tx.is_postgres, fence, undo).await?;
    }
    for event in &held.events {
        insert_event(conn, event, false, false).await?;
    }
    Ok(())
}

/// SQLite refuses every write on this connection while `query_only` is on.
async fn query_only(conn: &mut AnyConnection, on: bool) -> Result<(), BlokError> {
    let pragma = if on {
        "PRAGMA query_only = ON"
    } else {
        "PRAGMA query_only = OFF"
    };
    sqlx::query(pragma)
        .execute(conn)
        .await
        .map(drop)
        .map_err(|e| map_sql_err("sql.read", &e))
}

/// Runs `statements` in order: one alone, more than one in a single transaction (a savepoint
/// inside a block's transaction).
async fn run_all(
    conn: &mut AnyConnection,
    statements: &[SqlStatement],
    (is_postgres, may_write): (bool, bool),
    shapes: Option<&Shapes>,
) -> Result<Vec<SqlResult>, BlokError> {
    // Replicas creating the same table at once take turns, so handlers need no retry.
    let schema_change = is_postgres && statements.iter().any(|s| changes_schema(&s.sql));
    // A statement with `expect` must be undone when it fails; inside a block, a failed one alone
    // must not abort the block's transaction on Postgres.
    if let [single] = statements
        && !schema_change
        && single.expect.is_none()
        && Manager::get_transaction_depth(conn) == 0
    {
        return Ok(vec![run_statement(conn, single, shapes).await?]);
    }
    // A read may not take the write lock, and `query_only` refuses it.
    let begun = if may_write {
        begin_write(conn, is_postgres).await
    } else {
        conn.begin().await
    };
    let mut tx = begun.map_err(|e| map_sql_err("sql.begin", &e))?;
    if schema_change {
        sqlx::query(SCHEMA_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_sql_err("sql.lock", &e))?;
    }
    let mut results = Vec::with_capacity(statements.len());
    for (at, statement) in statements.iter().enumerate() {
        results.push(run_expected(&mut tx, statement, at + 1, is_postgres, shapes).await?);
    }
    tx.commit()
        .await
        .map_err(|e| answered(&e, map_sql_err("sql.commit", &e)))?;
    Ok(results)
}

/// `CREATE`, `ALTER` or `DROP` as the statement's first word. `CONCURRENTLY` is left out: Postgres
/// refuses it inside a transaction, so it runs unlocked as before.
/// shortcut: a statement that starts with a comment is not seen; strip comments if one ever matters.
fn changes_schema(sql: &str) -> bool {
    let mut words = sql.split_whitespace();
    let first = words.next().unwrap_or_default();
    ["CREATE", "ALTER", "DROP"]
        .iter()
        .any(|kw| first.eq_ignore_ascii_case(kw))
        && !words.any(|w| w.eq_ignore_ascii_case("CONCURRENTLY"))
}

/// Runs statement number `at` and checks its `expect`. The count is the rows it changed or
/// returned: Postgres reports it per statement; SQLite reports a `SELECT` with the last write's
/// count, so its writes are counted by `total_changes()` around it (triggers' writes included).
async fn run_expected(
    conn: &mut AnyConnection,
    statement: &SqlStatement,
    at: usize,
    is_postgres: bool,
    shapes: Option<&Shapes>,
) -> Result<SqlResult, BlokError> {
    let Some(expect) = statement.expect else {
        return run_statement(conn, statement, shapes).await;
    };
    let before = if is_postgres {
        0
    } else {
        total_changes(conn).await?
    };
    let result = run_statement(conn, statement, shapes).await?;
    let touched = if is_postgres {
        result.rows_affected
    } else {
        let returned = u64::try_from(result.rows.len()).unwrap_or(u64::MAX);
        (total_changes(conn).await? - before).max(returned)
    };
    if touched == expect.rows {
        return Ok(result);
    }
    Err(BlokError::business(
        CODE_SQL_EXPECT_FAILED,
        format!(
            "Statement {at} touched {touched} rows where it expected {}, so its list rolled back.",
            expect.rows
        ),
        "store.sql",
    ))
}

async fn total_changes(conn: &mut AnyConnection) -> Result<u64, BlokError> {
    let count: i64 = sqlx::query_scalar("SELECT total_changes()")
        .fetch_one(conn)
        .await
        .map_err(|e| map_sql_err("sql.expect", &e))?;
    Ok(u64::try_from(count).unwrap_or(0))
}

async fn run_statement(
    conn: &mut AnyConnection,
    statement: &SqlStatement,
    shapes: Option<&Shapes>,
) -> Result<SqlResult, BlokError> {
    let kinds: String = statement.params.iter().map(bound_kind).collect();
    let wrapped = match shapes {
        Some(shapes) => shapes
            .wrapped(conn, &statement.sql, &kinds)
            .await
            .map_err(|e| statement_err(&e))?,
        None => None,
    };
    let sql = wrapped
        .as_ref()
        .map_or(statement.sql.as_str(), |w| w.sql.as_str());
    let sql = keyed(conn, sql, &kinds);
    let result = fetch(conn, sql, &statement.params, wrapped.as_deref()).await;
    if let (Err(_), Some(shapes)) = (&result, shapes) {
        // Its table may have changed since it was described.
        shapes.forget(&statement.sql, &kinds);
    }
    result
}

async fn fetch(
    conn: &mut AnyConnection,
    sql: Cow<'_, str>,
    params: &[Value],
    wrapped: Option<&Wrapped>,
) -> Result<SqlResult, BlokError> {
    let query = params
        .iter()
        .fold(sqlx::query(AssertSqlSafe(sql.into_owned())), bind_json);
    let mut result = SqlResult::default();
    let mut stream = conn.fetch_many(query);
    while let Some(item) = stream.try_next().await.map_err(|e| statement_err(&e))? {
        match item {
            Either::Left(done) => result.rows_affected += done.rows_affected(),
            Either::Right(row) => {
                let mut row = row_to_json(&row)?;
                if let Some(wrapped) = wrapped {
                    wrapped.read(&mut row)?;
                }
                result.rows.push(row);
            }
        }
    }
    Ok(result)
}

/// A statement that breaks a constraint fails the same way on every try: an answer for the
/// route (`sql_constraint_failed`), not an outage a durable run should retry.
fn statement_err(err: &sqlx::Error) -> BlokError {
    match err.as_database_error() {
        // SQLSTATE class 22 (a day the calendar has not, a number out of range); SQLite has none.
        Some(db)
            if db
                .code()
                .is_some_and(|c| c.len() == 5 && c.starts_with("22")) =>
        {
            BlokError::business(
                CODE_SQL_INVALID_VALUE,
                format!("The statement could not take a value: {}", db.message()),
                "store.sql",
            )
        }
        Some(db) if !matches!(db.kind(), sqlx::error::ErrorKind::Other) => BlokError::business(
            CODE_SQL_CONSTRAINT_FAILED,
            format!("The statement broke a constraint: {}", db.message()),
            "store.sql",
        ),
        _ if is_decode(err) => decode_err(err),
        _ => answered(err, map_sql_err("sql.statement", err)),
    }
}

/// `mapped`, marked when the connection died with no answer from the server: what it was asked may
/// have been done. An error the server sent, a refusal or a shutdown, says it was not, except a
/// crash (`57P02`), which ends every session wherever it was.
fn answered(err: &sqlx::Error, mapped: BlokError) -> BlokError {
    let lost = match err {
        sqlx::Error::Database(db) => db.code().as_deref() == Some("57P02"),
        other => is_lost_connection(other),
    };
    if lost { lost_answer(mapped) } else { mapped }
}

/// sqlx could not read a value the statement returned: the same row fails the same way on every
/// try, so a durable run must not retry it (BLOK-71), and the statement may already have written.
fn is_decode(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::ColumnDecode { .. }
            | sqlx::Error::Decode(_)
            | sqlx::Error::AnyDriverError(_)
            | sqlx::Error::TypeNotFound { .. }
            | sqlx::Error::ColumnNotFound(_)
            | sqlx::Error::ColumnIndexOutOfBounds { .. }
    )
}

fn decode_err(err: &sqlx::Error) -> BlokError {
    BlokError::new(
        "store_sql_error",
        format!("SQL store operation \"sql.decode\" failed: {err}"),
        "store.sql",
        ErrorCategory::Internal,
    )
}

/// JSON parameter → SQL value. `null` is a text-typed NULL; objects and arrays bind as JSON text.
fn bind_json<'q>(
    query: Query<'q, Any, AnyArguments>,
    param: &Value,
) -> Query<'q, Any, AnyArguments> {
    match param {
        Value::Null => query.bind(None::<String>),
        Value::Bool(b) => query.bind(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => query.bind(i),
            None => query.bind(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => query.bind(s.clone()),
        other => query.bind(other.to_string()),
    }
}

/// sqlx caches a statement per connection by its text alone, prepared with the parameter types of
/// its first run, and Postgres reads a later run's bytes as those types: 2.5 after 100 reads as an
/// int8 (CORE-26). The types `bind_json` gives lead the text, so each type list has its own
/// statement; leading, so a trailing `--` comment cannot swallow them. SQLite types per value.
fn keyed<'a>(conn: &AnyConnection, sql: &'a str, kinds: &str) -> Cow<'a, str> {
    if kinds.is_empty() || conn.backend_name() != <sqlx::Postgres as Database>::NAME {
        return Cow::Borrowed(sql);
    }
    Cow::Owned(format!("/* blok:{kinds} */ {sql}"))
}

/// The SQL type `bind_json` binds `param` as: bool, int8, float8, or text (null, objects, arrays).
fn bound_kind(param: &Value) -> char {
    match param {
        Value::Bool(_) => 'b',
        Value::Number(n) if n.is_i64() => 'i',
        Value::Number(_) => 'f',
        _ => 't',
    }
}

fn row_to_json(row: &AnyRow) -> Result<Map<String, Value>, BlokError> {
    let mut out = Map::with_capacity(row.columns().len());
    for (idx, column) in row.columns().iter().enumerate() {
        out.insert(column.name().to_owned(), cell(row, idx)?);
    }
    Ok(out)
}

fn cell(row: &AnyRow, idx: usize) -> Result<Value, BlokError> {
    let decode = |e: sqlx::Error| decode_err(&e);
    let raw = row.try_get_raw(idx).map_err(decode)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = raw.type_info().kind();
    // SQLite keeps a `BOOLEAN` column's value as the integer 0 or 1: the column says it is one.
    let declared_bool = row
        .columns()
        .get(idx)
        .is_some_and(|c| c.type_info().kind() == AnyTypeInfoKind::Bool);
    Ok(match kind {
        AnyTypeInfoKind::Null => Value::Null,
        AnyTypeInfoKind::Bool => json!(row.try_get::<bool, _>(idx).map_err(decode)?),
        k if k.is_integer() && declared_bool => {
            json!(row.try_get::<i64, _>(idx).map_err(decode)? != 0)
        }
        k if k.is_integer() => json!(row.try_get::<i64, _>(idx).map_err(decode)?),
        AnyTypeInfoKind::Real | AnyTypeInfoKind::Double => {
            json!(row.try_get::<f64, _>(idx).map_err(decode)?)
        }
        AnyTypeInfoKind::Blob => json!(row.try_get::<Vec<u8>, _>(idx).map_err(decode)?),
        _ => json!(row.try_get::<String, _>(idx).map_err(decode)?),
    })
}

#[cfg(test)]
mod tests {
    use super::statement_err;

    #[test]
    fn a_value_sqlx_cannot_read_is_not_retried() {
        let err = sqlx::Error::ColumnDecode {
            index: "done".into(),
            source: "Any driver does not support the SQLite type".into(),
        };
        let got = statement_err(&err);
        assert!(!got.retryable, "{got:?}");
        assert!(!got.is_retryable_by_kernel(), "{got:?}");
        let outage = statement_err(&sqlx::Error::PoolTimedOut);
        assert!(outage.retryable, "an outage is still retried: {outage:?}");
    }

    #[test]
    fn only_a_closed_connection_is_retried_at_begin() {
        use super::is_lost_connection;
        let eof = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "expected 5 bytes");
        assert!(is_lost_connection(&sqlx::Error::Io(eof)));
        assert!(is_lost_connection(&sqlx::Error::Protocol(
            "stream ended".into()
        )));
        assert!(!is_lost_connection(&sqlx::Error::RowNotFound));
        assert!(!is_lost_connection(&sqlx::Error::PoolTimedOut));
    }
}
