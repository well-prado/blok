//! Port 4/6: `DispatchStore` implementation over `SqlStore` (atomic FIFO claim + heartbeat), and
//! queue model 2 (ADR 0051) in `dispatch_ranked`.

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::fair_queue::{self, FairClaim};
use blok_engine::{
    DeadLetter, DeadReason, DispatchItem, DispatchStatus, DispatchStore, QueueStats,
};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::{AssertSqlSafe, Connection, Row};

use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64, u32_from_i64};
use crate::wake_send::QUEUE;

/// The next free job of a queue, oldest first (`$1` the queue, `$2` now). `status <> 'completed'`
/// repeats the predicate of `blok_dispatch_live`, which SQLite asks for word for word: the claim
/// reads that index in order instead of sorting the backlog (BLOK-243). Jobs not yet due are
/// skipped row by row.
const NEXT_JOB: &str = "FROM blok_dispatch
     WHERE queue = $1 AND status <> 'completed'
       AND (status = 'pending' OR (status = 'claimed' AND lease_until_ms <= $2))
       AND (run_after_ms IS NULL OR run_after_ms <= $2)
     ORDER BY created_at_ms ASC, id ASC
     LIMIT 1";

/// Every column a message is decoded from.
pub(crate) const COLUMNS: &str = "id, queue, payload_json, status, claimed_by, lease_until_ms, \
     attempts, created_at_ms, run_after_ms, priority, expires_at_ms, max_attempts";

#[async_trait]
impl DispatchStore for SqlStore {
    async fn enqueue(&self, item: &DispatchItem) -> Result<(), BlokError> {
        let payload_json = serde_json::to_string(&item.payload)
            .map_err(|e| map_json_err("dispatch.enqueue", &e))?;
        sqlx::query(
            "INSERT INTO blok_dispatch
                (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms,
                 run_after_ms, priority, expires_at_ms, max_attempts)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (id) DO UPDATE SET
                queue = EXCLUDED.queue,
                payload_json = EXCLUDED.payload_json,
                status = EXCLUDED.status,
                claimed_by = EXCLUDED.claimed_by,
                lease_until_ms = EXCLUDED.lease_until_ms,
                attempts = EXCLUDED.attempts,
                run_after_ms = EXCLUDED.run_after_ms,
                priority = EXCLUDED.priority,
                expires_at_ms = EXCLUDED.expires_at_ms,
                max_attempts = EXCLUDED.max_attempts",
        )
        .bind(&item.id)
        .bind(&item.queue)
        .bind(payload_json)
        .bind(item.status.as_str())
        .bind(item.claimed_by.as_deref())
        .bind(item.lease_until_ms.map(to_i64))
        .bind(i64::from(item.attempts))
        .bind(to_i64(item.created_at_ms))
        .bind(item.run_after_ms.map(to_i64))
        .bind(i64::from(item.priority))
        .bind(item.expires_at_ms.map(to_i64))
        .bind(item.max_attempts.map(i64::from))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("dispatch.enqueue", &e))?;
        blok_engine::wakeups().wake_queues();
        self.announce(QUEUE);
        Ok(())
    }

    async fn claim_next(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError> {
        for _ in 0..5 {
            let mut conn = self.conn().await?;
            let mut tx = conn
                .begin()
                .await
                .map_err(|e| map_sql_err("dispatch.claim.begin", &e))?;
            let row = sqlx::query(AssertSqlSafe(format!("SELECT {COLUMNS} {NEXT_JOB}")))
                .bind(queue)
                .bind(to_i64(now_ms))
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| map_sql_err("dispatch.claim.select", &e))?;

            let Some(row) = row else {
                return Ok(None);
            };
            let mut item = decode_dispatch_row(&row)?;
            let lease_until = now_ms.saturating_add(lease_ms);
            let next_attempts = item.attempts + 1;
            let updated = sqlx::query(AssertSqlSafe(format!(
                "UPDATE blok_dispatch
                 SET status = 'claimed', claimed_by = $1, lease_until_ms = $2, attempts = $3
                 WHERE id = $4
                   AND (status = 'pending' OR (status = 'claimed' AND lease_until_ms <= $5))
                 RETURNING {}",
                self.no_flush()
            )))
            .bind(worker_id)
            .bind(to_i64(lease_until))
            .bind(i64::from(next_attempts))
            .bind(&item.id)
            .bind(to_i64(now_ms))
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| map_sql_err("dispatch.claim.update", &e))?;
            tx.commit()
                .await
                .map_err(|e| map_sql_err("dispatch.claim.commit", &e))?;

            if updated.is_some() {
                item.status = DispatchStatus::Claimed;
                item.claimed_by = Some(worker_id.to_owned());
                item.lease_until_ms = Some(lease_until);
                item.attempts = next_attempts;
                return Ok(Some(item));
            }
        }
        Ok(None)
    }

    async fn heartbeat(
        &self,
        id: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        let lease_until = now_ms.saturating_add(lease_ms);
        let res = sqlx::query(
            "UPDATE blok_dispatch SET lease_until_ms = $1
             WHERE id = $2 AND status = 'claimed' AND claimed_by = $3",
        )
        .bind(to_i64(lease_until))
        .bind(id)
        .bind(worker_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("dispatch.heartbeat", &e))?;
        Ok(res.rows_affected() > 0)
    }

    async fn release_claim(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        let res = sqlx::query(
            "UPDATE blok_dispatch
             SET status = 'pending', claimed_by = NULL, lease_until_ms = NULL
             WHERE id = $1 AND status = 'claimed' AND claimed_by = $2",
        )
        .bind(id)
        .bind(worker_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("dispatch.release_claim", &e))?;
        Ok(res.rows_affected() > 0)
    }

    async fn complete(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        let done = sqlx::query(AssertSqlSafe(format!(
            "UPDATE blok_dispatch
             SET status = 'completed', lease_until_ms = NULL
             WHERE id = $1 AND status = 'claimed' AND claimed_by = $2
             RETURNING {}",
            self.no_flush()
        )))
        .bind(id)
        .bind(worker_id)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("dispatch.complete", &e))?;
        Ok(done.is_some())
    }

    async fn claim_ranked(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError> {
        crate::dispatch_ranked::claim(self, queue, worker_id, lease_ms, now_ms).await
    }

    async fn claim_ranked_many(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
        max: usize,
    ) -> Result<Vec<DispatchItem>, BlokError> {
        crate::dispatch_ranked::claim_many(self, queue, worker_id, (lease_ms, now_ms), max).await
    }

    async fn claim_fair(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
        max: usize,
    ) -> Result<(Vec<DispatchItem>, bool), BlokError> {
        let (lease, now) = (to_i64(lease_ms), to_i64(now_ms));
        let ask = FairClaim {
            queue,
            group: None,
            pool: "",
            worker: worker_id,
            max,
            lease_ms: lease,
            now_ms: now,
            // `expire` moves them to the dead letters.
            expired: false,
        };
        let claimed = fair_queue::claim(self, ask).await?;
        let more = claimed.more && !claimed.jobs.is_empty();
        let items = claimed.jobs.into_iter().map(|job| DispatchItem {
            id: job.id,
            queue: queue.to_owned(),
            payload: job.payload,
            status: DispatchStatus::Claimed,
            claimed_by: Some(worker_id.to_owned()),
            lease_until_ms: Some(now_ms.saturating_add(lease_ms)),
            attempts: job.attempt,
            created_at_ms: from_i64(job.created_at_ms),
            max_attempts: job.max_attempts,
            ..DispatchItem::default()
        });
        Ok((items.collect(), more))
    }

    async fn adopt_fair(&self, queue: &str) -> Result<(), BlokError> {
        fair_queue::adopt(self, queue, true).await.map(|_| ())
    }

    async fn retry_later(
        &self,
        id: &str,
        worker_id: &str,
        run_after_ms: u64,
        error: &Value,
    ) -> Result<bool, BlokError> {
        crate::dispatch_ranked::retry_later(self, id, worker_id, run_after_ms, error).await
    }

    async fn dead_letter(
        &self,
        id: &str,
        worker_id: &str,
        reason: DeadReason,
        error: &Value,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        crate::dispatch_ranked::dead_letter(self, (id, worker_id), reason, error, now_ms).await
    }

    async fn wait_for_run(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        crate::dispatch_waiting::wait_for_run(self, id, worker_id).await
    }

    async fn settle_waiting(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
        crate::dispatch_waiting::settle(self, queue, now_ms).await
    }

    async fn expire(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
        crate::dispatch_ranked::expire(self, queue, now_ms).await
    }

    async fn dead_letters(
        &self,
        queue: Option<&str>,
        limit: u32,
    ) -> Result<Vec<DeadLetter>, BlokError> {
        crate::dispatch_ranked::dead_letters(self, queue, limit).await
    }

    async fn redrive(&self, id: &str, now_ms: u64) -> Result<bool, BlokError> {
        crate::dispatch_ranked::redrive(self, id, now_ms).await
    }

    async fn queue_stats(&self, now_ms: u64) -> Result<Vec<QueueStats>, BlokError> {
        crate::dispatch_ranked::stats(self, now_ms).await
    }
}

pub(crate) fn decode_dispatch_row(row: &AnyRow) -> Result<DispatchItem, BlokError> {
    let status_raw: String = row
        .try_get("status")
        .map_err(|e| map_sql_err("dispatch.row.status", &e))?;
    let status = DispatchStatus::parse_str(&status_raw).ok_or_else(|| {
        BlokError::unexpected(
            format!("Unknown dispatch status \"{status_raw}\"."),
            "store.sql",
        )
    })?;
    let payload_raw: String = row
        .try_get("payload_json")
        .map_err(|e| map_sql_err("dispatch.row.payload", &e))?;
    let payload =
        serde_json::from_str(&payload_raw).map_err(|e| map_json_err("dispatch.row", &e))?;
    Ok(DispatchItem {
        id: row
            .try_get("id")
            .map_err(|e| map_sql_err("dispatch.row.id", &e))?,
        queue: row
            .try_get("queue")
            .map_err(|e| map_sql_err("dispatch.row.queue", &e))?,
        payload,
        status,
        claimed_by: row
            .try_get("claimed_by")
            .map_err(|e| map_sql_err("dispatch.row.claimed_by", &e))?,
        lease_until_ms: row
            .try_get::<Option<i64>, _>("lease_until_ms")
            .map_err(|e| map_sql_err("dispatch.row.lease", &e))?
            .map(from_i64),
        attempts: u32_from_i64(
            row.try_get("attempts")
                .map_err(|e| map_sql_err("dispatch.row.attempts", &e))?,
        ),
        created_at_ms: from_i64(
            row.try_get("created_at_ms")
                .map_err(|e| map_sql_err("dispatch.row.created", &e))?,
        ),
        run_after_ms: optional_ms(row, "run_after_ms")?,
        priority: i16::try_from(
            row.try_get::<i64, _>("priority")
                .map_err(|e| map_sql_err("dispatch.row.priority", &e))?,
        )
        .unwrap_or_default(),
        expires_at_ms: optional_ms(row, "expires_at_ms")?,
        max_attempts: optional_ms(row, "max_attempts")?
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
    })
}

fn optional_ms(row: &AnyRow, column: &str) -> Result<Option<u64>, BlokError> {
    Ok(row
        .try_get::<Option<i64>, _>(column)
        .map_err(|e| map_sql_err("dispatch.row", &e))?
        .map(from_i64))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use blok_engine::{SqlGateway, SqlStatement};

    use super::NEXT_JOB;
    use crate::SqlStore;

    async fn run(store: &SqlStore, sql: String) -> String {
        let statement = SqlStatement {
            sql,
            params: Vec::new(),
            expect: None,
        };
        format!("{:?}", store.run(&[statement]).await.unwrap()[0].rows)
    }

    /// The claim follows `blok_dispatch_live` and sorts nothing, however long the backlog.
    async fn claims_in_index_order(store: &SqlStore, explain: &str) {
        let backlog =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
             INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms)
             SELECT 'plan-' || CAST(i AS TEXT), 'plan', '{}',
                    CASE WHEN i % 2 = 0 THEN 'pending' ELSE 'completed' END, 0, i FROM n";
        run(store, backlog.to_owned()).await;
        run(store, "ANALYZE blok_dispatch".to_owned()).await;
        let next = NEXT_JOB.replace("$1", "'plan'").replace("$2", "9000");
        let plan = run(store, format!("{explain} SELECT id {next}")).await;
        assert!(plan.contains("blok_dispatch_live"), "{plan}");
        assert!(!plan.contains("Sort") && !plan.contains("B-TREE"), "{plan}");
        run(
            store,
            "DELETE FROM blok_dispatch WHERE queue = 'plan'".to_owned(),
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite_claims_a_backlog_in_index_order() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        claims_in_index_order(&store, "EXPLAIN QUERY PLAN").await;
    }

    #[tokio::test]
    async fn postgres_claims_a_backlog_in_index_order() {
        let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
            return;
        };
        let store = SqlStore::connect(&dsn).await.unwrap();
        claims_in_index_order(&store, "EXPLAIN").await;
        store.close().await;
    }
}
