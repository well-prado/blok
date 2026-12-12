//! `SqlGateway` over `SqlStore`: the project database lent to nodes that declare `effects: ["db"]`
//! (ADR 0020), or read-only to `db.read` nodes. Statements run on the store's own pool, the same
//! database as the run journal.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{SqlGateway, SqlResult, SqlStatement};
use futures::TryStreamExt;
use serde_json::{Map, Value, json};
use sqlx::any::{AnyArguments, AnyRow, AnyTypeInfoKind};
use sqlx::query::Query;
use sqlx::{Any, AnyConnection, Column, Connection, Either, Executor, Row, ValueRef};

use crate::store::{Db, SCHEMA_LOCK, SqlStore, map_sql_err};

#[async_trait]
impl SqlGateway for SqlStore {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let mut conn = self.conn().await?;
        run_all(&mut conn, statements, self.is_postgres).await
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        if let Some(pool) = &self.read_pool {
            let mut conn = pool
                .acquire()
                .await
                .map_err(|e| map_sql_err("acquire", &e))?;
            return run_all(&mut conn, statements, true).await;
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
            query_only(&mut conn, true).await?;
            let results = run_all(&mut conn, &statements, false).await;
            query_only(&mut conn, false).await?;
            results
        })
        .await
        .map_err(|e| {
            BlokError::new(
                "sql_read_failed",
                e.to_string(),
                "store.sql",
                ErrorCategory::Internal,
            )
        })?
    }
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

/// Runs `statements` in order: one alone, more than one in a single transaction.
async fn run_all(
    conn: &mut AnyConnection,
    statements: &[SqlStatement],
    is_postgres: bool,
) -> Result<Vec<SqlResult>, BlokError> {
    // Replicas creating the same table at once take turns, so handlers need no retry.
    let schema_change = is_postgres && statements.iter().any(|s| changes_schema(&s.sql));
    if let [single] = statements
        && !schema_change
    {
        return Ok(vec![run_statement(conn, single).await?]);
    }
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("sql.begin", &e))?;
    if schema_change {
        sqlx::query(SCHEMA_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_sql_err("sql.lock", &e))?;
    }
    let mut results = Vec::with_capacity(statements.len());
    for statement in statements {
        results.push(run_statement(&mut tx, statement).await?);
    }
    tx.commit()
        .await
        .map_err(|e| map_sql_err("sql.commit", &e))?;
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

async fn run_statement(
    conn: &mut AnyConnection,
    statement: &SqlStatement,
) -> Result<SqlResult, BlokError> {
    let query = statement
        .params
        .iter()
        .fold(sqlx::query(&statement.sql), bind_json);
    let mut result = SqlResult::default();
    let mut stream = conn.fetch_many(query);
    while let Some(item) = stream
        .try_next()
        .await
        .map_err(|e| map_sql_err("sql.statement", &e))?
    {
        match item {
            Either::Left(done) => result.rows_affected += done.rows_affected(),
            Either::Right(row) => result.rows.push(row_to_json(&row)?),
        }
    }
    Ok(result)
}

/// JSON parameter → SQL value. `null` is a text-typed NULL; objects and arrays bind as JSON text.
fn bind_json<'q>(
    query: Query<'q, Any, AnyArguments<'q>>,
    param: &Value,
) -> Query<'q, Any, AnyArguments<'q>> {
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

fn row_to_json(row: &AnyRow) -> Result<Map<String, Value>, BlokError> {
    let mut out = Map::with_capacity(row.columns().len());
    for (idx, column) in row.columns().iter().enumerate() {
        out.insert(column.name().to_owned(), cell(row, idx)?);
    }
    Ok(out)
}

fn cell(row: &AnyRow, idx: usize) -> Result<Value, BlokError> {
    let decode = |e: sqlx::Error| map_sql_err("sql.decode", &e);
    let raw = row.try_get_raw(idx).map_err(decode)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = raw.type_info().kind();
    Ok(match kind {
        AnyTypeInfoKind::Null => Value::Null,
        AnyTypeInfoKind::Bool => json!(row.try_get::<bool, _>(idx).map_err(decode)?),
        k if k.is_integer() => json!(row.try_get::<i64, _>(idx).map_err(decode)?),
        AnyTypeInfoKind::Real | AnyTypeInfoKind::Double => {
            json!(row.try_get::<f64, _>(idx).map_err(decode)?)
        }
        AnyTypeInfoKind::Blob => json!(row.try_get::<Vec<u8>, _>(idx).map_err(decode)?),
        _ => json!(row.try_get::<String, _>(idx).map_err(decode)?),
    })
}
