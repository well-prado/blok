//! The soonest moment the app has work that needs it awake (BLOK-136 wake hints): a durable
//! run's next attempt, resume or `wait` timeout, a queued job falling due, a failure to tell, or the
//! next call of a stream source that polls.

use blok_domain::BlokError;
use sqlx::Row;

use crate::store::{SqlStore, from_i64, map_sql_err};

/// `blok_runs.next_at_ms` of unfinished runs (a waiting run without a timeout has none), and per
/// queued job: when a pending one falls due (`run_after_ms`, else at once) or when a claimed
/// one's lease runs out (its holder died, so another worker takes it then). Crons are left out:
/// the platform computes them from the schedule. So are the jobs of a fair queue only outside
/// workers pull (ADR 0063): their request wakes the app. So are those a paused workflow leaves
/// waiting (`blok_engine::PAUSED_QUEUES`).
const NEXT_WAKE_SQL: &str = "SELECT MIN(t) AS next_at FROM (
        SELECT MIN(next_at_ms) AS t FROM blok_runs
         WHERE status IN ('running', 'waiting', 'unwinding') AND next_at_ms IS NOT NULL
        UNION ALL
        SELECT MIN(due_at_ms) AS t FROM blok_run_failures WHERE told_at_ms IS NULL
        UNION ALL
        SELECT MIN(next_at_ms) AS t FROM blok_stream_sources
        UNION ALL
        SELECT MIN(CASE WHEN status = 'pending' THEN COALESCE(run_after_ms, created_at_ms)
                        ELSE lease_until_ms END) AS t
          FROM blok_dispatch
         WHERE status <> 'completed' AND status IN ('pending', 'claimed')
           AND (grp IS NULL OR queue IN
               (SELECT queue FROM blok_queue_limits WHERE level = 0 AND in_app = 1))
           AND (status = 'claimed' OR queue NOT IN
               (SELECT meta_key FROM blok_studio_metadata WHERE namespace = 'blok.pauses.queues'))
     ) AS wakes";

impl SqlStore {
    /// When the app next has work (ms since 1970; a past time means now), or `None` when nothing
    /// is scheduled.
    pub async fn next_wake_ms(&self) -> Result<Option<u64>, BlokError> {
        let row = sqlx::query(NEXT_WAKE_SQL)
            .fetch_one(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("next_wake", &e))?;
        let next: Option<i64> = row
            .try_get("next_at")
            .map_err(|e| map_sql_err("next_wake.row", &e))?;
        Ok(next.map(from_i64))
    }
}

#[cfg(test)]
mod tests {
    use crate::SqlStore;

    async fn exec(store: &SqlStore, sql: &str) {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
    }

    async fn run(store: &SqlStore, id: &str, status: &str, next_at: &str) {
        exec(
            store,
            &format!(
                "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
                 updated_at_ms, next_at_ms) VALUES ('{id}', 'wf@1', '{status}', '{{}}', 1, 1, {next_at})"
            ),
        )
        .await;
    }

    async fn job(store: &SqlStore, id: &str, status: &str, created: u64, after: &str, lease: &str) {
        exec(
            store,
            &format!(
                "INSERT INTO blok_dispatch (id, queue, payload_json, status, lease_until_ms,
                 attempts, created_at_ms, run_after_ms)
                 VALUES ('{id}', 'q', '{{}}', '{status}', {lease}, 0, {created}, {after})"
            ),
        )
        .await;
    }

    #[tokio::test]
    async fn nothing_scheduled_means_no_wake() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        assert_eq!(store.next_wake_ms().await.unwrap(), None);
        // Finished runs, waits without a timeout and finished jobs schedule nothing.
        run(&store, "done", "completed", "500").await;
        run(&store, "parked", "waiting", "NULL").await;
        job(&store, "j_done", "completed", 400, "NULL", "NULL").await;
        assert_eq!(store.next_wake_ms().await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_soonest_run_or_job_wins() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        run(&store, "timeout", "waiting", "90000").await;
        run(&store, "retry", "running", "70000").await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(70_000));
        job(&store, "delayed", "pending", 10, "60000", "NULL").await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(60_000));
        job(&store, "orphan", "claimed", 10, "NULL", "50000").await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(50_000));
        exec(
            &store,
            "INSERT INTO blok_run_failures VALUES
             ('a', 'failed', 'wf@1', '', '', 'c', 'm', 1, 1, 1, 40000, NULL),
             ('b', 'failed', 'wf@1', '', '', 'c', 'm', 1, 1, 1, 30, 31)",
        )
        .await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(40_000));
        // A pending job with no delay is due since it was queued.
        job(&store, "now", "pending", 20, "NULL", "NULL").await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(20));
        // Nobody takes the jobs of a paused queue; one under way still ends.
        let paused = blok_engine::PAUSED_QUEUES;
        exec(
            &store,
            &format!("INSERT INTO blok_studio_metadata VALUES ('{paused}', 'q', '{{}}', 1)"),
        )
        .await;
        assert_eq!(store.next_wake_ms().await.unwrap(), Some(40_000));
    }
}
