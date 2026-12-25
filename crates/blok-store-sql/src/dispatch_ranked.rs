//! Queue model 2 (ADR 0051) over `blok_dispatch`: a claim by priority that skips expired and
//! locked rows, retries with backoff, and dead letters in `blok_dispatch_dead`. Only a queue whose
//! trigger sets `deadLetter` uses it; every other queue keeps the FIFO claim of `dispatch.rs`.

use std::sync::atomic::Ordering;

use blok_domain::BlokError;
use blok_engine::{DeadLetter, DeadReason, DispatchItem, QueueStats};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::{AssertSqlSafe, Connection, Row};

use crate::dispatch::{COLUMNS, decode_dispatch_row};
use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64};

/// Due, unexpired, and free (pending, or claimed with a lease that ran out); `$1` is the queue and
/// `$2` now.
const READY: &str = "queue = $1
    AND (status = 'pending' OR (status = 'claimed' AND lease_until_ms <= $2))
    AND (run_after_ms IS NULL OR run_after_ms <= $2)
    AND (expires_at_ms IS NULL OR expires_at_ms > $2)";

/// Follows `blok_dispatch_ranked`, so a claim reads the index in order instead of sorting the
/// backlog; a message back from a backoff keeps its place by when it was first queued.
const ORDER: &str = "ORDER BY priority DESC, created_at_ms ASC, id ASC";

/// The columns a dead letter keeps, in `blok_dispatch_dead`'s order.
const DEAD_COLUMNS: &str =
    "id, queue, payload_json, attempts, created_at_ms, priority, max_attempts, last_error_json";

/// A dead letter that comes back under an id that died before replaces the old one.
const DEAD_UPSERT: &str = "ON CONFLICT (id) DO UPDATE SET
    queue = EXCLUDED.queue, payload_json = EXCLUDED.payload_json, attempts = EXCLUDED.attempts,
    created_at_ms = EXCLUDED.created_at_ms, priority = EXCLUDED.priority,
    max_attempts = EXCLUDED.max_attempts, last_error_json = EXCLUDED.last_error_json,
    reason = EXCLUDED.reason, dead_at_ms = EXCLUDED.dead_at_ms";

pub(crate) async fn claim(
    store: &SqlStore,
    queue: &str,
    worker_id: &str,
    lease_ms: u64,
    now_ms: u64,
) -> Result<Option<DispatchItem>, BlokError> {
    let items = claim_many(store, queue, worker_id, (lease_ms, now_ms), 1).await?;
    Ok(items.into_iter().next())
}

/// Up to `max` messages, first to last. Postgres takes them in one statement, so a queue that
/// falls behind catches up in one round trip instead of one per message (CLOUD-221).
pub(crate) async fn claim_many(
    store: &SqlStore,
    queue: &str,
    worker_id: &str,
    (lease_ms, now_ms): (u64, u64),
    max: usize,
) -> Result<Vec<DispatchItem>, BlokError> {
    let lease_until = to_i64(now_ms.saturating_add(lease_ms));
    if !store.is_postgres {
        let mut items = Vec::new();
        while items.len() < max {
            match claim_one_writer(store, queue, worker_id, lease_until, now_ms).await {
                Ok(Some(item)) => items.push(item),
                Ok(None) => break,
                // What is claimed already must run; the next claim meets the error again.
                Err(_) if !items.is_empty() => break,
                Err(error) => return Err(error),
            }
        }
        return Ok(items);
    }
    // Concurrent consumers each lock different rows instead of all racing for the oldest ones.
    // `max` is in the text, not a parameter: a cached plan then knows it reads a few rows of the
    // index and never sorts the backlog.
    let sql = format!(
        "UPDATE blok_dispatch
         SET status = 'claimed', claimed_by = $3, lease_until_ms = $4, attempts = attempts + 1
         WHERE id = ANY(ARRAY(SELECT id FROM blok_dispatch WHERE {READY} {ORDER}
                              FOR UPDATE SKIP LOCKED LIMIT {max}))
         RETURNING {COLUMNS}, {}",
        store.no_flush()
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(queue)
        .bind(to_i64(now_ms))
        .bind(worker_id)
        .bind(lease_until)
        .fetch_all(&mut *store.conn().await?)
        .await
        .map_err(|e| map_sql_err("dispatch.claim_ranked", &e))?;
    let mut items = rows
        .iter()
        .map(decode_dispatch_row)
        .collect::<Result<Vec<_>, _>>()?;
    // An UPDATE returns its rows in no given order.
    items.sort_by(|a, b| {
        (b.priority, a.created_at_ms, &a.id).cmp(&(a.priority, b.created_at_ms, &b.id))
    });
    Ok(items)
}

/// SQLite has one writer: read the first ready row and take it in the same transaction.
async fn claim_one_writer(
    store: &SqlStore,
    queue: &str,
    worker_id: &str,
    lease_until: i64,
    now_ms: u64,
) -> Result<Option<DispatchItem>, BlokError> {
    let mut conn = store.conn().await?;
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("dispatch.claim_ranked.begin", &e))?;
    let select = format!("SELECT {COLUMNS} FROM blok_dispatch WHERE {READY} {ORDER} LIMIT 1");
    let row = sqlx::query(AssertSqlSafe(select))
        .bind(queue)
        .bind(to_i64(now_ms))
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_sql_err("dispatch.claim_ranked.select", &e))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut item = decode_dispatch_row(&row)?;
    sqlx::query(
        "UPDATE blok_dispatch
         SET status = 'claimed', claimed_by = $1, lease_until_ms = $2, attempts = attempts + 1
         WHERE id = $3",
    )
    .bind(worker_id)
    .bind(lease_until)
    .bind(&item.id)
    .execute(&mut *tx)
    .await
    .map_err(|e| map_sql_err("dispatch.claim_ranked.update", &e))?;
    tx.commit()
        .await
        .map_err(|e| map_sql_err("dispatch.claim_ranked.commit", &e))?;
    item.status = blok_engine::DispatchStatus::Claimed;
    item.claimed_by = Some(worker_id.to_owned());
    item.lease_until_ms = Some(from_i64(lease_until));
    item.attempts += 1;
    Ok(Some(item))
}

pub(crate) async fn retry_later(
    store: &SqlStore,
    id: &str,
    worker_id: &str,
    run_after_ms: u64,
    error: &Value,
) -> Result<bool, BlokError> {
    let res = sqlx::query(
        "UPDATE blok_dispatch
         SET status = 'pending', claimed_by = NULL, lease_until_ms = NULL, run_after_ms = $3,
             last_error_json = $4
         WHERE id = $1 AND status = 'claimed' AND claimed_by = $2",
    )
    .bind(id)
    .bind(worker_id)
    .bind(to_i64(run_after_ms))
    .bind(error.to_string())
    .execute(&mut *store.conn().await?)
    .await
    .map_err(|e| map_sql_err("dispatch.retry_later", &e))?;
    Ok(res.rows_affected() > 0)
}

pub(crate) async fn dead_letter(
    store: &SqlStore,
    (id, worker_id): (&str, &str),
    reason: DeadReason,
    error: &Value,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let filter = "id = $1 AND status = 'claimed' AND claimed_by = $2";
    let moved = move_to_dead(
        store,
        filter,
        &[id, worker_id],
        (reason, Some(error.to_string())),
        now_ms,
    )
    .await?;
    Ok(moved > 0)
}

pub(crate) async fn expire(store: &SqlStore, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
    if store.is_postgres && !store.dispatch_analyzed.load(Ordering::Relaxed) {
        analyze_new_table(store).await?;
    }
    let filter = "queue = $1 AND status = 'pending' AND expires_at_ms <= CAST($2 AS BIGINT)";
    let now = now_ms.to_string();
    move_to_dead(
        store,
        filter,
        &[queue, &now],
        (DeadReason::Expired, None),
        now_ms,
    )
    .await
}

/// Gives `blok_dispatch` its first statistics as soon as it holds rows. Without any, Postgres sorts
/// the whole backlog on every claim instead of reading `blok_dispatch_ranked` in order, until
/// autovacuum gets to the table (a minute or more).
async fn analyze_new_table(store: &SqlStore) -> Result<(), BlokError> {
    let err = |e: sqlx::Error| map_sql_err("dispatch.analyze", &e);
    let mut conn = store.conn().await?;
    let row = sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM pg_stats WHERE schemaname = ANY (current_schemas(false))
                          AND tablename = 'blok_dispatch') AS known,
                EXISTS (SELECT 1 FROM blok_dispatch) AS filled",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(err)?;
    let known: bool = row.try_get("known").map_err(err)?;
    let filled: bool = row.try_get("filled").map_err(err)?;
    if !known && !filled {
        return Ok(());
    }
    // Once per process, whoever wins: a role that may not analyze gets a warning, not an error.
    if !store.dispatch_analyzed.swap(true, Ordering::Relaxed) && !known {
        sqlx::query("ANALYZE blok_dispatch")
            .execute(&mut *conn)
            .await
            .map_err(err)?;
    }
    Ok(())
}

/// Moves the rows `filter` picks (over `$1`, `$2`) to the dead letters and deletes them, in one
/// statement on Postgres and one transaction on SQLite. `$3` is the reason, `$4` the dead time and
/// `$5` the error (null keeps the row's last one).
pub(crate) async fn move_to_dead(
    store: &SqlStore,
    filter: &str,
    args: &[&str; 2],
    (reason, error): (DeadReason, Option<String>),
    now_ms: u64,
) -> Result<u64, BlokError> {
    let pick = |from: &str| {
        format!(
            "SELECT id, queue, payload_json, attempts, created_at_ms, priority, max_attempts,
                    COALESCE(CAST($5 AS TEXT), last_error_json), $3, CAST($4 AS BIGINT)
             FROM {from} WHERE {filter}"
        )
    };
    let insert = |select: String| {
        format!(
            "INSERT INTO blok_dispatch_dead ({DEAD_COLUMNS}, reason, dead_at_ms) {select} {DEAD_UPSERT}"
        )
    };
    let bind = |sql: String| {
        sqlx::query(AssertSqlSafe(sql))
            .bind(args[0].to_owned())
            .bind(args[1].to_owned())
            .bind(reason.as_str())
            .bind(to_i64(now_ms))
            .bind(error.clone())
    };
    let mut conn = store.conn().await?;
    if store.is_postgres {
        let sql = format!(
            "WITH gone AS (DELETE FROM blok_dispatch WHERE {filter} RETURNING *) {}",
            insert(pick("gone").replace(&format!("WHERE {filter}"), ""))
        );
        let done = bind(sql)
            .execute(&mut *conn)
            .await
            .map_err(|e| map_sql_err("dispatch.dead", &e))?;
        return Ok(done.rows_affected());
    }
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("dispatch.dead.begin", &e))?;
    let done = bind(insert(pick("blok_dispatch")))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("dispatch.dead.insert", &e))?;
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM blok_dispatch WHERE {filter}"
    )))
    .bind(args[0].to_owned())
    .bind(args[1].to_owned())
    .execute(&mut *tx)
    .await
    .map_err(|e| map_sql_err("dispatch.dead.delete", &e))?;
    tx.commit()
        .await
        .map_err(|e| map_sql_err("dispatch.dead.commit", &e))?;
    Ok(done.rows_affected())
}

pub(crate) async fn dead_letters(
    store: &SqlStore,
    queue: Option<&str>,
    limit: u32,
) -> Result<Vec<DeadLetter>, BlokError> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT {DEAD_COLUMNS}, reason, dead_at_ms FROM blok_dispatch_dead
         WHERE (CAST($1 AS TEXT) IS NULL OR queue = $1)
         ORDER BY dead_at_ms DESC, id ASC LIMIT $2"
    )))
    .bind(queue.map(str::to_owned))
    .bind(i64::from(limit))
    .fetch_all(&mut *store.conn().await?)
    .await
    .map_err(|e| map_sql_err("dispatch.dead_letters", &e))?;
    rows.iter().map(decode_dead).collect()
}

fn decode_dead(row: &AnyRow) -> Result<DeadLetter, BlokError> {
    let get_text = |col: &str| -> Result<Option<String>, BlokError> {
        row.try_get(col)
            .map_err(|e| map_sql_err("dispatch.dead.row", &e))
    };
    let get_int = |col: &str| -> Result<Option<i64>, BlokError> {
        row.try_get(col)
            .map_err(|e| map_sql_err("dispatch.dead.row", &e))
    };
    let payload_raw = get_text("payload_json")?.unwrap_or_default();
    let payload =
        serde_json::from_str(&payload_raw).map_err(|e| map_json_err("dispatch.dead", &e))?;
    let error = get_text("last_error_json")?
        .map(|raw| serde_json::from_str(&raw).unwrap_or(Value::String(raw)));
    let reason_raw = get_text("reason")?.unwrap_or_default();
    let reason = DeadReason::parse_str(&reason_raw).unwrap_or(DeadReason::Failed);
    let item = DispatchItem {
        id: get_text("id")?.unwrap_or_default(),
        queue: get_text("queue")?.unwrap_or_default(),
        payload,
        attempts: u32::try_from(get_int("attempts")?.unwrap_or(0)).unwrap_or(u32::MAX),
        created_at_ms: from_i64(get_int("created_at_ms")?.unwrap_or(0)),
        priority: i16::try_from(get_int("priority")?.unwrap_or(0)).unwrap_or_default(),
        max_attempts: get_int("max_attempts")?.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
        ..DispatchItem::default()
    };
    Ok(DeadLetter {
        item,
        reason,
        error,
        dead_at_ms: from_i64(get_int("dead_at_ms")?.unwrap_or(0)),
    })
}

pub(crate) async fn redrive(store: &SqlStore, id: &str, now_ms: u64) -> Result<bool, BlokError> {
    let mut conn = store.conn().await?;
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("dispatch.redrive.begin", &e))?;
    let back = sqlx::query(
        "INSERT INTO blok_dispatch
            (id, queue, payload_json, status, attempts, created_at_ms, priority, max_attempts)
         SELECT id, queue, payload_json, 'pending', 0, $2, priority, max_attempts
         FROM blok_dispatch_dead WHERE id = $1
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(to_i64(now_ms))
    .execute(&mut *tx)
    .await
    .map_err(|e| map_sql_err("dispatch.redrive.insert", &e))?;
    if back.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("DELETE FROM blok_dispatch_dead WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("dispatch.redrive.delete", &e))?;
    tx.commit()
        .await
        .map_err(|e| map_sql_err("dispatch.redrive.commit", &e))?;
    store.announce(crate::wake_send::QUEUE);
    Ok(true)
}

pub(crate) async fn stats(store: &SqlStore, now_ms: u64) -> Result<Vec<QueueStats>, BlokError> {
    let mut conn = store.conn().await?;
    let live = sqlx::query(
        "SELECT queue,
            SUM(CASE WHEN status = 'pending' AND (run_after_ms IS NULL OR run_after_ms <= $1)
                THEN 1 ELSE 0 END) AS ready,
            SUM(CASE WHEN status = 'pending' AND run_after_ms > $1 THEN 1 ELSE 0 END) AS delayed,
            SUM(CASE WHEN status IN ('claimed', 'waiting') THEN 1 ELSE 0 END) AS running,
            MIN(CASE WHEN status = 'pending' AND (run_after_ms IS NULL OR run_after_ms <= $1)
                THEN COALESCE(run_after_ms, created_at_ms) END) AS oldest
         FROM blok_dispatch WHERE status <> 'completed' GROUP BY queue",
    )
    .bind(to_i64(now_ms))
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| map_sql_err("dispatch.stats", &e))?;
    let dead = sqlx::query("SELECT queue, COUNT(*) AS dead FROM blok_dispatch_dead GROUP BY queue")
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| map_sql_err("dispatch.stats.dead", &e))?;
    let mut by: std::collections::BTreeMap<String, QueueStats> = std::collections::BTreeMap::new();
    for row in &live {
        let queue: String = row.try_get("queue").map_err(|e| map_sql_err("stats", &e))?;
        let count = |col: &str| -> u64 { from_i64(row.try_get::<i64, _>(col).unwrap_or(0)) };
        let oldest: Option<i64> = row.try_get("oldest").unwrap_or(None);
        by.insert(
            queue.clone(),
            QueueStats {
                queue,
                ready: count("ready"),
                delayed: count("delayed"),
                running: count("running"),
                dead: 0,
                oldest_ready_ms: oldest.map(|at| now_ms.saturating_sub(from_i64(at))),
            },
        );
    }
    for row in &dead {
        let queue: String = row.try_get("queue").map_err(|e| map_sql_err("stats", &e))?;
        let n = from_i64(row.try_get::<i64, _>("dead").unwrap_or(0));
        by.entry(queue.clone())
            .or_insert_with(|| QueueStats {
                queue,
                ..QueueStats::default()
            })
            .dead = n;
    }
    Ok(by.into_values().collect())
}
