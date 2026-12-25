//! Messages whose run waits (`wait`, a child run), put aside until it ends (BLOK-382). They have a
//! status of their own, so no claim, expiry or scale-to-zero wake counts them.

use blok_domain::BlokError;
use blok_engine::{DeadReason, RunStatus, run_error};
use sqlx::Row;

use crate::dispatch_ranked::move_to_dead;
use crate::store::{SqlStore, map_sql_err};

/// The messages of `$1` put aside, with how their runs are.
const WAITING: &str = "SELECT d.id AS id, r.status AS status, r.error_text AS error
     FROM blok_dispatch d LEFT JOIN blok_runs r ON r.run_id = 'job:' || d.id
     WHERE d.queue = $1 AND d.status = 'waiting'";

pub(crate) async fn wait_for_run(
    store: &SqlStore,
    id: &str,
    worker_id: &str,
) -> Result<bool, BlokError> {
    let res = sqlx::query(
        "UPDATE blok_dispatch
         SET status = 'waiting', claimed_by = NULL, lease_until_ms = NULL
         WHERE id = $1 AND status = 'claimed' AND claimed_by = $2",
    )
    .bind(id)
    .bind(worker_id)
    .execute(&mut *store.conn().await?)
    .await
    .map_err(|e| map_sql_err("dispatch.wait_for_run", &e))?;
    Ok(res.rows_affected() > 0)
}

pub(crate) async fn settle(store: &SqlStore, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("dispatch.settle_waiting", &e);
    let rows = sqlx::query(WAITING)
        .bind(queue)
        .fetch_all(&mut *store.conn().await?)
        .await
        .map_err(err)?;
    let mut still = 0;
    for row in rows {
        let id: String = row.try_get("id").map_err(err)?;
        let status: Option<String> = row.try_get("status").map_err(err)?;
        match status.as_deref().and_then(RunStatus::parse_str) {
            Some(status) if status.is_open() => still += 1,
            Some(status) if status != RunStatus::Completed => {
                let error: Option<String> = row.try_get("error").map_err(err)?;
                let error = run_error(error.as_deref()).to_string();
                let filter = "id = $1 AND status = $2";
                let why = (DeadReason::Failed, Some(error));
                move_to_dead(store, filter, &[&id, "waiting"], why, now_ms).await?;
            }
            _ => complete(store, &id).await?,
        }
    }
    Ok(still)
}

async fn complete(store: &SqlStore, id: &str) -> Result<(), BlokError> {
    sqlx::query(
        "UPDATE blok_dispatch SET status = 'completed' WHERE id = $1 AND status = 'waiting'",
    )
    .bind(id)
    .execute(&mut *store.conn().await?)
    .await
    .map_err(|e| map_sql_err("dispatch.settle_waiting", &e))?;
    Ok(())
}
