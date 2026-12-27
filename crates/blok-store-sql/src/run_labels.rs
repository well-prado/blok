//! A run's tags and its number among the runs of its workflow, both rows of `blok_run_tags`
//! (BLOK-423, BLOK-435). They stay as long as the run, also when its trace goes first.
//!
//! The background writer of the traces numbers a run once its first execution was recorded, in a
//! transaction of its own: a counter the start of every run waited for would put the runs of a
//! workflow in one line.

use std::collections::{BTreeMap, HashSet};

use blok_domain::BlokError;
use blok_engine::{TraceRun, is_try};
use sqlx::{AnyConnection, AssertSqlSafe, Row};

use crate::store::{begin_write, map_sql_err, to_i64};
use crate::trace::placeholders;

/// The row that holds a run's number. No workflow's tag has this name.
pub(crate) const NUMBER: &str = "#";

/// Rows per statement, four parameters each.
const ROWS_PER_STATEMENT: usize = 500;

/// A run to number, with its tags.
#[derive(Debug)]
pub(crate) struct Labelled {
    run_id: String,
    workflow_id: String,
    started_at_ms: u64,
    tags: BTreeMap<String, String>,
    /// Nothing was ever saved under its id before.
    new: bool,
}

impl Labelled {
    pub(crate) fn of(run: &TraceRun, new: bool) -> Self {
        Self {
            run_id: run.run_id.clone(),
            workflow_id: run.workflow_id.clone(),
            started_at_ms: run.started_at_ms,
            tags: run.facts.tags.clone(),
            new,
        }
    }
}

/// A row of `blok_run_tags`: run, name, value, and when a run nothing else is kept of started.
pub(crate) type TagRow<'a> = (&'a str, &'a str, &'a str, u64);

/// Writes the tags of the runs, and a number for each that has none.
pub(crate) async fn write(
    conn: &mut AnyConnection,
    postgres: bool,
    runs: &[Labelled],
) -> Result<(), BlokError> {
    let fail = |e: sqlx::Error| map_sql_err("trace.labels", &e);
    let mut tx = begin_write(conn, postgres).await.map_err(fail)?;
    if postgres {
        // As the traces: a crash may lose the last few ms of them.
        sqlx::query("SET LOCAL synchronous_commit = off")
            .execute(&mut *tx)
            .await
            .map_err(fail)?;
    }
    let numbers = numbers(&mut tx, runs).await.map_err(fail)?;
    let mut rows: Vec<TagRow<'_>> = Vec::new();
    let mut tagged = HashSet::new();
    for run in runs {
        // Two executions of one run may come together.
        if !tagged.insert(&*run.run_id) {
            continue;
        }
        let mut row = |name, value| rows.push((&run.run_id, name, value, run.started_at_ms));
        if let Some(number) = numbers.get(run.run_id.as_str()) {
            row(NUMBER, number);
        }
        for (name, value) in &run.tags {
            row(name, value);
        }
    }
    insert(&mut tx, &rows).await.map_err(fail)?;
    tx.commit().await.map_err(fail)
}

/// The number of each run that had none, in the order they started.
async fn numbers<'a>(
    conn: &mut AnyConnection,
    runs: &'a [Labelled],
) -> Result<BTreeMap<&'a str, String>, sqlx::Error> {
    let old: Vec<&str> = runs.iter().filter(|r| !r.new).map(|r| &*r.run_id).collect();
    let mut seen = numbered(conn, &old).await?;
    let mut of: BTreeMap<&str, Vec<&Labelled>> = BTreeMap::new();
    for run in runs {
        if !run.workflow_id.is_empty() && !is_try(&run.run_id) && seen.insert(run.run_id.clone()) {
            of.entry(&run.workflow_id).or_default().push(run);
        }
    }
    if of.is_empty() {
        return Ok(BTreeMap::new());
    }
    // The workflows come in one order, so two replicas never wait for each other in a circle.
    let sql = format!(
        "INSERT INTO blok_run_numbers (workflow_id, last) VALUES {}
         ON CONFLICT (workflow_id) DO UPDATE SET last = blok_run_numbers.last + EXCLUDED.last
         RETURNING workflow_id, last",
        placeholders(of.len(), 2)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for (workflow, runs) in &of {
        query = query.bind(*workflow).bind(to_i64(runs.len() as u64));
    }
    let mut given = BTreeMap::new();
    for row in query.fetch_all(&mut *conn).await? {
        let workflow: String = row.try_get("workflow_id")?;
        let last: i64 = row.try_get("last")?;
        let mut runs = of.remove(workflow.as_str()).unwrap_or_default();
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        for (run, number) in runs.iter().zip((1..=last).rev()) {
            given.insert(run.run_id.as_str(), number.to_string());
        }
    }
    Ok(given)
}

/// Those of `ids` with a number.
async fn numbered(conn: &mut AnyConnection, ids: &[&str]) -> Result<HashSet<String>, sqlx::Error> {
    let mut found = HashSet::new();
    for chunk in ids.chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT run_id FROM blok_run_tags WHERE name = '{NUMBER}' AND run_id IN {}",
            placeholders(1, chunk.len())
        );
        let mut query = sqlx::query_scalar(AssertSqlSafe(sql)).persistent(false);
        for id in chunk {
            query = query.bind(*id);
        }
        found.extend(query.fetch_all(&mut *conn).await?);
    }
    Ok(found)
}

/// Adds tag rows, each of a run and a name once; one a run already has stays, and only learns that
/// its run has a journal by now. A row says when its run started as the list of runs
/// does, so the runs of a tag come in the order of their index.
pub(crate) async fn insert(
    conn: &mut AnyConnection,
    rows: &[TagRow<'_>],
) -> Result<(), sqlx::Error> {
    let keep = "DO UPDATE SET durable = EXCLUDED.durable
             WHERE blok_run_tags.durable < EXCLUDED.durable";
    put(conn, rows, keep).await
}

/// The same, a value over the one the run has under its name.
pub(crate) async fn replace(
    conn: &mut AnyConnection,
    rows: &[TagRow<'_>],
) -> Result<(), sqlx::Error> {
    let newest = "DO UPDATE SET value = EXCLUDED.value, durable = EXCLUDED.durable
             WHERE blok_run_tags.value <> EXCLUDED.value
                OR blok_run_tags.durable < EXCLUDED.durable";
    put(conn, rows, newest).await
}

async fn put(
    conn: &mut AnyConnection,
    rows: &[TagRow<'_>],
    on_conflict: &str,
) -> Result<(), sqlx::Error> {
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "INSERT INTO blok_run_tags (run_id, name, value, started_at_ms, durable)
             SELECT v.column1, v.column2, v.column3, COALESCE(
                (SELECT r.created_at_ms FROM blok_runs r WHERE r.run_id = v.column1),
                (SELECT t.started_at_ms FROM blok_trace_runs t WHERE t.run_id = v.column1),
                v.column4),
                CASE WHEN EXISTS (SELECT 1 FROM blok_runs j WHERE j.run_id = v.column1)
                    THEN 1 ELSE 0 END
             FROM (VALUES {}) AS v WHERE true
             ON CONFLICT (run_id, name) {on_conflict}",
            placeholders(chunk.len(), 4)
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
        for (run_id, name, value, at) in chunk {
            query = query
                .bind(*run_id)
                .bind(*name)
                .bind(*value)
                .bind(to_i64(*at));
        }
        query.execute(&mut *conn).await?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use blok_engine::{SqlGateway, SqlStatement};
    use serde_json::json;
    use sqlx::Connection;

    use super::*;
    use crate::SqlStore;

    /// Holds the file's write lock for a while, as another process that writes does.
    async fn hold(url: &str) -> tokio::task::JoinHandle<()> {
        let mut other = AnyConnection::connect(url).await.unwrap();
        let (held, wait) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn(async move {
            let tx = other.begin_with("BEGIN IMMEDIATE").await.unwrap();
            held.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
            tx.commit().await.unwrap();
        });
        wait.await.unwrap();
        holder
    }

    fn statement(sql: &str) -> SqlStatement {
        SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        }
    }

    #[tokio::test]
    async fn on_sqlite_a_transaction_that_reads_first_waits_for_the_writer() {
        let path = std::env::temp_dir().join(format!("blok-busy-{}.sqlite", std::process::id()));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let store = SqlStore::connect(&url).await.unwrap();
        let run: TraceRun = serde_json::from_value(json!({
            "runId": "run_1", "workflowId": "workflows/seats@1", "ok": true, "errorCode": null,
            "durationMs": 1.0, "startedAtMs": 1
        }))
        .unwrap();

        let holder = hold(&url).await;
        let mut conn = store.conn().await.unwrap();
        // Its number is asked for before it is given.
        let labels = write(&mut conn, false, &[Labelled::of(&run, false)]).await;
        drop(conn);
        holder.await.unwrap();
        assert!(labels.is_ok(), "{labels:?}");

        store
            .run(&[statement("CREATE TABLE seats (id INTEGER)")])
            .await
            .unwrap();
        let holder = hold(&url).await;
        let list = [
            statement("SELECT COUNT(*) AS n FROM seats"),
            statement("INSERT INTO seats VALUES (7)"),
        ];
        let taken = store.run(&list).await;
        holder.await.unwrap();
        assert!(taken.is_ok(), "{taken:?}");

        store.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
