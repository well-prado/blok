//! A request to stop a run, written on it and on the unfinished runs it started (BLOK-416).

use blok_domain::BlokError;
use blok_engine::{CancelledRun, Fence, RunCancel, RunStatus, SignalTarget};
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, AssertSqlSafe, Connection, Row};

use crate::kv::EVERYONE;
use crate::store::{SqlStore, from_i64, map_sql_err, to_i64};
use crate::wake_send::RUNS;

/// A run asked to stop that did not begin its undos: nothing of it starts any more.
pub(crate) const STOPPING: &str = "cancel_at_ms IS NOT NULL AND status = 'running'";

/// The run and every run started under it, at any depth.
const TREE: &str = "run_id IN (
    WITH RECURSIVE tree(run_id) AS (
        SELECT CAST($7 AS TEXT)
        UNION
        SELECT child.run_id FROM blok_runs child JOIN tree ON child.parent_run_id = tree.run_id)
    SELECT run_id FROM tree)";

/// The unfinished run that holds a key, else the first in line for it, else one still undoing.
const HOLDER: &str = "SELECT run_id FROM blok_runs
    WHERE run_key = $1 AND status IN ('running', 'waiting', 'queued', 'unwinding')
    ORDER BY CASE status WHEN 'queued' THEN 1 WHEN 'unwinding' THEN 2 ELSE 0 END,
        created_at_ms, run_id LIMIT 1";

pub(crate) async fn cancel_run(
    store: &SqlStore,
    target: &SignalTarget,
    cancel: &RunCancel,
    once: bool,
) -> Result<Vec<CancelledRun>, BlokError> {
    let mut conn = store.conn().await?;
    let Some(id) = named(&mut conn, target, cancel, once).await? else {
        return Ok(Vec::new());
    };
    let err = |at: &str, e: &sqlx::Error| map_sql_err(&format!("cancel_run.{at}"), e);
    let mut tx = conn.begin().await.map_err(|e| err("begin", &e))?;
    // The run first, alone: one that ended by itself keeps what it started.
    ask(&mut tx, "run_id = $7", &id, cancel).await?;
    let root = sqlx::query("SELECT run_id, status, cancel_at_ms FROM blok_runs WHERE run_id = $1")
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| err("read", &e))?;
    let Some(root) = root.as_ref().map(standing).transpose()? else {
        return Ok(Vec::new());
    };
    let mut reached = vec![root];
    if reached.iter().all(CancelledRun::stops) {
        reached.extend(ask(&mut tx, TREE, &id, cancel).await?);
    }
    tx.commit().await.map_err(|e| err("commit", &e))?;
    if reached.iter().any(|run| run.status == RunStatus::Unwinding) {
        store.announce(RUNS);
    }
    tell_holders(store, &reached);
    Ok(reached)
}

/// The processes these runs work in hear of it at once (BLOK-463), not at their next look.
fn tell_holders(store: &SqlStore, reached: &[CancelledRun]) {
    let working = |run: &&CancelledRun| run.asked && run.status == RunStatus::Running;
    for run in reached.iter().filter(working) {
        blok_engine::stops().raise(&run.run_id);
        if store.is_postgres {
            let note = format!("s {EVERYONE} {}", run.run_id);
            store.kv_notes.send(&store.db, note);
        }
    }
}

/// Asks the unfinished runs started under a run, at any depth, to stop, and not the run (BLOK-421).
pub(crate) async fn cancel_children(
    store: &SqlStore,
    run_id: &str,
    cancel: &RunCancel,
) -> Result<(), BlokError> {
    let which = format!("run_id <> $7 AND {TREE}");
    let reached = ask(&mut *store.conn().await?, &which, run_id, cancel).await?;
    if reached.iter().any(|run| run.status == RunStatus::Unwinding) {
        store.announce(RUNS);
    }
    tell_holders(store, &reached);
    Ok(())
}

pub(crate) async fn cancel_asked(store: &SqlStore, fence: &Fence) -> Result<bool, BlokError> {
    stopping(&mut *store.conn().await?, &fence.run_id).await
}

/// Whether the run was asked to stop and did not begin its undos.
pub(crate) async fn stopping(conn: &mut AnyConnection, run_id: &str) -> Result<bool, BlokError> {
    let sql = format!("SELECT 1 FROM blok_runs WHERE run_id = $1 AND {STOPPING}");
    let row = sqlx::query(AssertSqlSafe(sql))
        .bind(run_id)
        .fetch_optional(conn)
        .await
        .map_err(|e| map_sql_err("cancel_asked", &e))?;
    Ok(row.is_some())
}

/// The id of the run a request names.
async fn named(
    conn: &mut AnyConnection,
    target: &SignalTarget,
    cancel: &RunCancel,
    once: bool,
) -> Result<Option<String>, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("cancel_run.key", &e);
    let key = match target {
        SignalTarget::Run(id) => return Ok(Some(id.clone())),
        SignalTarget::Key(key) => key,
    };
    if once && let Some(by) = &cancel.by {
        let before: Option<String> = sqlx::query_scalar(
            "SELECT run_id FROM blok_runs WHERE cancelled_by = $1 AND run_key = $2 LIMIT 1",
        )
        .bind(by)
        .bind(key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(err)?;
        if before.is_some() {
            return Ok(before);
        }
    }
    sqlx::query_scalar(HOLDER)
        .bind(key)
        .fetch_optional(conn)
        .await
        .map_err(err)
}

/// Writes the request on the unfinished runs `which` picks (`$7` the run) that had none. One with
/// no live lease is due at once as `unwinding`, under a generation nobody holds.
async fn ask(
    conn: &mut AnyConnection,
    which: &str,
    id: &str,
    cancel: &RunCancel,
) -> Result<Vec<CancelledRun>, BlokError> {
    let idle = "(status <> 'running' OR lease_until_ms IS NULL OR lease_until_ms <= $3)";
    let or = |now: &str, column: &str| format!("CASE WHEN {idle} THEN {now} ELSE {column} END");
    let sql = format!(
        "UPDATE blok_runs SET cancel_reason = $1, cancelled_by = $2, cancel_at_ms = $3,
            cancel_undo = $4, error_text = $5 || run_id || $6, updated_at_ms = $3,
            status = {}, generation = {}, attempt = {}, next_at_ms = {}, owner = {},
            lease_until_ms = {}, wakeup_step_key = {}, wakeup_at_ms = {}
         WHERE {which} AND status IN ('running', 'waiting', 'queued') AND cancel_at_ms IS NULL
         RETURNING run_id, status, cancel_at_ms",
        or("'unwinding'", "status"),
        or("generation + 1", "generation"),
        or("0", "attempt"),
        or("$3", "next_at_ms"),
        or("NULL", "owner"),
        or("NULL", "lease_until_ms"),
        or("NULL", "wakeup_step_key"),
        or("NULL", "wakeup_at_ms"),
    );
    // The run's own error, its id left to the statement: it may write several runs.
    let text = BlokError::run_cancelled("\n").to_string();
    let (before, after) = text.split_once('\n').unwrap_or((&text, ""));
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(&cancel.reason)
        .bind(cancel.by.as_deref())
        .bind(to_i64(cancel.at_ms))
        .bind(i64::from(cancel.undo))
        .bind(before)
        .bind(after)
        .bind(id)
        .fetch_all(conn)
        .await
        .map_err(|e| map_sql_err("cancel_run", &e))?;
    rows.iter().map(standing).collect()
}

fn standing(row: &AnyRow) -> Result<CancelledRun, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("cancel_run.row", &e);
    let status: String = row.try_get("status").map_err(err)?;
    let status = RunStatus::parse_str(&status).ok_or_else(|| {
        BlokError::unexpected(format!("Unknown run status \"{status}\"."), "store.sql")
    })?;
    let asked: Option<i64> = row.try_get("cancel_at_ms").map_err(err)?;
    Ok(CancelledRun {
        run_id: row.try_get("run_id").map_err(err)?,
        status,
        asked: asked.is_some(),
    })
}

pub(crate) fn decode(row: &AnyRow) -> Result<Option<RunCancel>, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("decode_run.cancel", &e);
    let at: Option<i64> = row.try_get("cancel_at_ms").map_err(err)?;
    let Some(at) = at else {
        return Ok(None);
    };
    let reason: Option<String> = row.try_get("cancel_reason").map_err(err)?;
    let undo: Option<i64> = row.try_get("cancel_undo").map_err(err)?;
    Ok(Some(RunCancel {
        reason: reason.unwrap_or_default(),
        by: row.try_get("cancelled_by").map_err(err)?,
        at_ms: from_i64(at),
        undo: undo != Some(0),
    }))
}
