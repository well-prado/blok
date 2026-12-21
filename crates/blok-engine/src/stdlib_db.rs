//! What the database concurrency nodes share (`db/claim@1`, `lock/acquire@1`, `lock/release@1`,
//! `limit/check@1`, `once/claim@1`, `counter/incr@1`): each runs one short list of statements on
//! the project database through `ctx.sql`, so inside a `transaction` block its write commits or
//! rolls back with the block's. Each list is portable (`INSERT .. ON CONFLICT .. DO UPDATE ..
//! WHERE .. RETURNING` on SQLite 3.35+ and Postgres 14+): the conflicting row is locked before
//! its `WHERE` is read, so two runs never both win a lock, a key or a slot of a limit.
//!
//! Times come from the engine's clock, in milliseconds since 1970, and are answered as RFC 3339.
//! Their tables (`blok_locks`, `blok_limits`, `blok_once`, `blok_counters`) are host migration 8.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use chrono::DateTime;
use futures::future::BoxFuture;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Map, Value, json};

use crate::context::NodeContext;
use crate::nodes::SystemDeps;
use crate::ports::{Clock, NodeHandler, SqlGateway, SqlResult, SqlStatement};
use crate::stdlib::encode;

/// The code of input the JSON schema lets through but the node refuses.
pub(crate) const INVALID: &str = "invalid_input";
/// Keys longer than this are refused: a key is a name, not a payload.
pub(crate) const MAX_KEY: usize = 512;
/// The longest lease, lock, window or time to live: 31 days.
pub(crate) const MAX_MS: i64 = 31 * 24 * 3600 * 1000;

/// What a database node does with its input, its context and the clock's time (ms since 1970).
pub(crate) type DbRun =
    for<'a> fn(&'a Value, &'a NodeContext, i64) -> BoxFuture<'a, Result<Value, BlokError>>;

struct DbNode {
    contract: NodeContract,
    clock: Arc<dyn Clock>,
    run: DbRun,
}

/// The handler of a database node, registered when the engine lends the project database.
pub(crate) fn db_node(
    contract: NodeContract,
    run: DbRun,
    deps: &SystemDeps,
) -> Option<Arc<dyn NodeHandler>> {
    deps.sql.as_ref()?;
    Some(Arc::new(DbNode {
        contract,
        clock: Arc::clone(&deps.clock),
        run,
    }))
}

#[async_trait]
impl NodeHandler for DbNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let now_ms = ctx.now_ms.unwrap_or_else(|| self.clock.now_ms());
        (self.run)(&input, ctx, now(now_ms)).await
    }
}

/// The project database, or the error a node without it gives.
pub(crate) fn database(ctx: &NodeContext, id: &str) -> Result<Arc<dyn SqlGateway>, BlokError> {
    ctx.sql.clone().ok_or_else(|| {
        BlokError::invalid_input(
            format!("{id} needs the project database (serve --db, or dev)."),
            id,
        )
    })
}

/// The calling step (`<runId>:<stepKey>`), the same on every retry and replay of it, so a step
/// that runs again finds the lock or key it took; `None` outside a run.
pub(crate) fn owner(ctx: &NodeContext) -> Option<String> {
    match (&ctx.run_id, &ctx.step_key) {
        (Some(run), Some(step)) => Some(format!("{run}:{step}")),
        _ => None,
    }
}

/// A fresh random token (128 bits, hex).
pub(crate) fn token(ctx: &NodeContext) -> Result<String, BlokError> {
    let mut bytes = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| BlokError::unexpected("The random source failed.", &ctx.contract.id))?;
    Ok(encode(&bytes, "hex").unwrap_or_default())
}

/// The input's `key`, trimmed: present, not blank, at most [`MAX_KEY`] characters.
pub(crate) fn key(input: &Value, ctx: &NodeContext) -> Result<String, BlokError> {
    let key = input
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if key.is_empty() || key.chars().count() > MAX_KEY {
        let why = format!("\"key\" must hold 1 to {MAX_KEY} characters.");
        return Err(ctx.fail(INVALID, why));
    }
    Ok(key.to_owned())
}

/// An integer field between `min` and `max`, or `default` when it is missing.
pub(crate) fn bounded(
    input: &Value,
    field: &str,
    (min, max): (i64, i64),
    default: Option<i64>,
    ctx: &NodeContext,
) -> Result<i64, BlokError> {
    let given = input.get(field).filter(|v| !v.is_null());
    let value = match (given, default) {
        (None, Some(default)) => Some(default),
        (given, _) => given.and_then(Value::as_i64),
    };
    match value {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(ctx.fail(
            INVALID,
            format!("\"{field}\" must be an integer from {min} to {max}."),
        )),
    }
}

/// The clock's time as a SQL integer.
pub(crate) fn now(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

/// Milliseconds since 1970 as RFC 3339 in UTC, with milliseconds.
pub(crate) fn iso_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// One statement without `expect`.
pub(crate) fn statement(sql: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params,
        expect: None,
    }
}

/// The first row statement `at` of a list returned.
pub(crate) fn first_row(done: &[SqlResult], at: usize) -> Option<&Map<String, Value>> {
    done.get(at).and_then(|r| r.rows.first())
}

/// An integer column of a row (a driver may answer a `BIGINT` as a float or as text).
pub(crate) fn cell(row: &Map<String, Value>, column: &str) -> Option<i64> {
    match row.get(column)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(float_to_i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)] // a SQL BIGINT the driver sent as a float
fn float_to_i64(f: f64) -> i64 {
    f as i64
}

/// A nullable integer parameter: Postgres binds a null as text, so the statement casts it.
pub(crate) fn nullable(ms: Option<i64>) -> Value {
    ms.map_or(Value::Null, |ms| json!(ms))
}

/// Whether the database is Postgres: there `1 = 1` is a boolean, in SQLite the integer 1. The
/// gateway does not say which database it lends, and a node that guesses wrong still runs: the
/// SQLite form of its statement is correct on Postgres too, only slower under contention.
pub(crate) async fn is_postgres(db: &Arc<dyn SqlGateway>) -> Result<bool, BlokError> {
    let probe = statement("SELECT (1 = 1) AS probe", Vec::new());
    let done = db.run(std::slice::from_ref(&probe)).await?;
    Ok(first_row(&done, 0).and_then(|row| row.get("probe")) == Some(&Value::Bool(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_cells() {
        assert_eq!(iso_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_ms(1_766_000_000_123), "2025-12-17T19:33:20.123Z");
        let row = json!({ "a": 5, "b": "7", "c": 2.0, "d": null });
        let row = row.as_object().cloned().unwrap_or_default();
        assert_eq!(
            ["a", "b", "c", "d"].map(|c| cell(&row, c)),
            [Some(5), Some(7), Some(2), None]
        );
    }
}
