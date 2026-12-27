//! The one look a process takes before it leaves its database alone (BLOK-480, ADR 0078): whether
//! another process uses it, and when work next falls due.

use blok_domain::BlokError;
use blok_engine::rest;
use sqlx::Row;
use sqlx::postgres::PgListener;

use crate::kv::KV_CHANNEL;
use crate::store::{SqlStore, from_i64, map_sql_err, now_ms, to_i64};

/// Set by a server that runs no workers, for the workers of its database.
const NO_WORKERS_KEY: &str = "blok:serves-without-workers";
/// How long after its last start such a server counts as one that may come back.
const NO_WORKERS_MS: u64 = 7 * 86_400_000;

/// The last statement of the `LISTEN blok_kv` of a server that tells the workers of its work.
const LISTEN_AND_TELL: &str = "LISTEN \"blok_kv\" /* tells the workers */";

/// Every BLOK process on Postgres keeps one connection whose last statement was this `LISTEN`
/// (`kv.rs`), one of an older version too. A session Postgres does not show is not counted, and
/// neither is a process behind a pooler that shares sessions: no rest then. Beside them, those that
/// tell the workers over HTTP (BLOK-682).
const LISTENERS: &str = "SELECT COUNT(*) AS listeners,
        COUNT(*) FILTER (WHERE query = $4) AS tellers
    FROM pg_stat_activity
    WHERE datname = current_database() AND query LIKE 'LISTEN \"blok_kv\"%'";

/// The soonest retry, resume, `wait` timeout or step deadline of a run, failure to
/// tell or call of a source that polls, and the soonest job of the queues in `$3` (a JSON list), as
/// `next_wake_ms` has them.
const NEXT_DUE: &str = "SELECT MIN(t) FROM (
        SELECT MIN(next_at_ms) AS t FROM blok_runs
         WHERE status IN ('running', 'waiting', 'unwinding') AND next_at_ms IS NOT NULL
        UNION ALL
        SELECT MIN(d.due_at_ms) FROM blok_run_deadlines d JOIN blok_runs r ON r.run_id = d.run_id
         WHERE d.alerted_at_ms IS NULL AND r.status IN ('running', 'waiting', 'queued', 'unwinding')
        UNION ALL
        SELECT MIN(due_at_ms) FROM blok_run_failures WHERE told_at_ms IS NULL
        UNION ALL
        SELECT MIN(next_at_ms) FROM blok_stream_sources
        UNION ALL
        SELECT MIN(CASE WHEN status = 'pending' THEN COALESCE(run_after_ms, created_at_ms)
                        ELSE lease_until_ms END)
          FROM blok_dispatch
         WHERE status <> 'completed' AND status IN ('pending', 'claimed')
           AND queue IN (SELECT json_array_elements_text(CAST($3 AS JSON)))
     ) AS due";

/// Opens the `LISTEN` of `ctx.kv`, which says whether the workers are told of this process's work.
pub(crate) async fn listen_kv(dsn: &str) -> Result<PgListener, BlokError> {
    let mut listener = crate::realtime::listen(dsn, KV_CHANNEL).await?;
    if rest().is_shared() {
        sqlx::query(LISTEN_AND_TELL)
            .execute(&mut listener)
            .await
            .map_err(|e| map_sql_err("listen", &e))?;
    }
    Ok(listener)
}

/// What the look found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestLook {
    /// This process is the only one whose work could go unheard.
    pub alone: bool,
    /// When this process's workers next have work (ms since 1970; a past time means now).
    pub next_due_ms: Option<u64>,
}

impl SqlStore {
    /// `queues`: those this process's workers serve, or `None` when it runs no workers.
    pub async fn rest_look(&self, queues: Option<&[String]>) -> Result<RestLook, BlokError> {
        if !self.is_postgres {
            return Ok(RestLook {
                alone: false,
                next_due_ms: None,
            });
        }
        let sql = format!(
            "SELECT l.listeners, l.tellers, ({NEXT_DUE}) AS next_at,
                (SELECT COUNT(*) FROM blok_kv WHERE kv_key = $1 AND expires_at_ms > $2) AS others
             FROM ({LISTENERS}) AS l"
        );
        let err = |e: sqlx::Error| map_sql_err("rest_look", &e);
        // Built from this file's constants only.
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(NO_WORKERS_KEY)
            .bind(to_i64(now_ms()))
            .bind(serde_json::json!(queues.unwrap_or_default()).to_string())
            .bind(LISTEN_AND_TELL)
            .fetch_one(&mut *self.conn().await?)
            .await
            .map_err(err)?;
        let listeners: i64 = row.try_get("listeners").map_err(err)?;
        let tellers: i64 = row.try_get("tellers").map_err(err)?;
        let others: i64 = row.try_get("others").map_err(err)?;
        let next: Option<i64> = row.try_get("next_at").map_err(err)?;
        Ok(RestLook {
            alone: match queues {
                Some(_) => listeners - tellers == 1 && others == 0,
                None => listeners == 1 || rest().is_shared(),
            },
            next_due_ms: next.filter(|_| queues.is_some()).map(from_i64),
        })
    }

    /// Says that a server without workers uses this database: it may start again at any time and
    /// queue work, so the workers elsewhere keep listening.
    pub async fn say_no_workers(&self) -> Result<(), BlokError> {
        let now = now_ms();
        sqlx::query(crate::kv::UPSERT)
            .bind(NO_WORKERS_KEY)
            .bind("true")
            .bind(to_i64(now + NO_WORKERS_MS))
            .bind(to_i64(now))
            .execute(&mut *self.conn().await?)
            .await
            .map(drop)
            .map_err(|e| map_sql_err("say_no_workers", &e))
    }

    /// Takes [`Self::say_no_workers`] back: the workers hear of this server another way (BLOK-491).
    pub async fn workers_are_told(&self) -> Result<(), BlokError> {
        sqlx::query("DELETE FROM blok_kv WHERE kv_key = $1")
            .bind(NO_WORKERS_KEY)
            .execute(&mut *self.conn().await?)
            .await
            .map(drop)
            .map_err(|e| map_sql_err("workers_are_told", &e))
    }
}
