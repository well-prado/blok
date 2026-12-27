//! Retention (ADR 0029): deletes what a project no longer needs, in small batches, so no lock is
//! held long:
//! - finished runs older than the retention age, with every row keyed by their id;
//! - traces of runs with no journal (`"durable": false`) older than the age, and spans outside
//!   services sent (CLOUD-15) received before it, counted with them;
//! - with an age of their own (`RetentionAges::traces`), traces older than it of any run that ended,
//!   while the run stays;
//! - with `RetentionAges::plain`, traces older than it of runs that kept no journal and succeeded
//!   (BLOK-384);
//! - stored plans no run references, once a newer plan of their workflow exists;
//! - queue jobs that ran, enqueued before the age, and leases past their end;
//! - idempotency rows past their expiry, and the expired rows of the concurrency nodes' tables
//!   (`blok_locks`, `blok_limits`, `blok_once`, `blok_counters`), counted with them;
//! - counts of runs by duration (`blok_run_durations`) and failures told to the workflows that hear
//!   of them (`blok_run_failures`) after 8 days;
//! - what AI models used, by run after 32 days and by day after 400;
//! - Studio's sessions past their end, and the record of who did what there after 400 days.
//!
//! A run is finished only in a status of [`FINISHED`]; any other status, including one added
//! later, is kept.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use blok_engine::{ConcurrencyLeaseStore, rest};
use sqlx::AnyConnection;
use sqlx::AssertSqlSafe;

use crate::store::{SqlStore, map_sql_err, now_ms, to_i64};

/// Statuses a run never leaves. Must match the predicate of the `blok_runs_finished` index.
pub(crate) const FINISHED: &str =
    "('completed', 'failed', 'compensated', 'abandoned', 'cancelled')";

/// Tables keyed by `run_id` whose rows go with their run. A table that adds rows to a run (a
/// deadline, a child) adds itself here.
pub(crate) const RUN_TABLES: &[&str] = &[
    "blok_run_steps",
    "blok_run_events",
    "blok_run_undos",
    "blok_run_signals",
    "blok_run_deadlines",
    "blok_run_tags",
    "blok_trace_spans",
    "blok_trace_runs",
];

/// The rows that go with a trace. Its run, when it stays, keeps its number and tags.
const TRACE_TABLES: &[&str] = &["blok_trace_spans", "blok_run_tags"];

/// Traces of runs with no journal row older than `$1`; returns their ids.
const UNJOURNALED_TRACES: &str = "DELETE FROM blok_trace_runs WHERE run_id IN (
    SELECT t.run_id FROM blok_trace_runs t
    WHERE t.started_at_ms < $1
      AND NOT EXISTS (SELECT 1 FROM blok_runs r WHERE r.run_id = t.run_id)
    LIMIT $2) RETURNING run_id";

/// The same, only of runs that succeeded: a failure is what one looks for later.
const PLAIN_TRACES: &str = "DELETE FROM blok_trace_runs WHERE run_id IN (
    SELECT t.run_id FROM blok_trace_runs t
    WHERE t.started_at_ms < $1 AND t.ok = 1
      AND NOT EXISTS (SELECT 1 FROM blok_runs r WHERE r.run_id = t.run_id)
    LIMIT $2) RETURNING run_id";

/// Traces older than `$1` of runs that ended or have no journal row; returns their ids. An open
/// run keeps its trace, which its next attempt adds to.
fn old_traces() -> String {
    format!(
        "DELETE FROM blok_trace_runs WHERE run_id IN (
            SELECT t.run_id FROM blok_trace_runs t
            WHERE t.started_at_ms < $1
              AND NOT EXISTS (SELECT 1 FROM blok_runs r
                  WHERE r.run_id = t.run_id AND r.status NOT IN {FINISHED})
            LIMIT $2) RETURNING run_id"
    )
}

/// Spans outside services sent (CLOUD-15) received before `$1`.
const OLD_OUTSIDE_SPANS: &str = "DELETE FROM blok_trace_external_spans
    WHERE (trace_id, span_id) IN (
        SELECT trace_id, span_id FROM blok_trace_external_spans
        WHERE received_at_ms < $1 LIMIT $2)";

const UNUSED_PLANS: &str = "DELETE FROM blok_workflow_plans WHERE plan_hash IN (
    SELECT p.plan_hash FROM blok_workflow_plans p
    WHERE p.created_at_ms < $1
      AND NOT EXISTS (SELECT 1 FROM blok_runs r WHERE r.plan_hash = p.plan_hash)
      AND EXISTS (SELECT 1 FROM blok_workflow_plans n
                  WHERE n.workflow_id = p.workflow_id AND n.created_at_ms > p.created_at_ms)
    LIMIT $2)";

const EXPIRED_IDEMPOTENCY: &str = "DELETE FROM blok_idempotency
    WHERE (workflow, step_id, runtime_kind, idem_key) IN (
        SELECT workflow, step_id, runtime_kind, idem_key FROM blok_idempotency
        WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= $1 LIMIT $2)";

/// Jobs that ran, enqueued before `$1`. A job whose id is enqueued again meanwhile queues once, so
/// its row stays as long as a finished run does; dead letters are another table, and stay.
const COMPLETED_JOBS: &str = "DELETE FROM blok_dispatch WHERE id IN (
    SELECT id FROM blok_dispatch
    WHERE status = 'completed' AND created_at_ms < $1 LIMIT $2)";

/// Leases a replica that died never released: past their end nobody holds them.
const EXPIRED_LEASES: &str = "DELETE FROM blok_leases WHERE (scope, lease_key, owner_id) IN (
    SELECT scope, lease_key, owner_id FROM blok_leases WHERE expires_at_ms <= $1 LIMIT $2)";

/// Rows of `lock/acquire@1`, `limit/check@1`, `once/claim@1` and `counter/incr@1` past their
/// `expires_at_ms` (`$1` now), at most `$2` per table.
const EXPIRED_KEYS: &[&str] = &[
    "DELETE FROM blok_locks WHERE lock_key IN (
        SELECT lock_key FROM blok_locks WHERE expires_at_ms <= $1 LIMIT $2)",
    "DELETE FROM blok_limits WHERE (limit_key, window_start_ms) IN (
        SELECT limit_key, window_start_ms FROM blok_limits WHERE expires_at_ms <= $1 LIMIT $2)",
    "DELETE FROM blok_once WHERE once_key IN (
        SELECT once_key FROM blok_once
        WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= $1 LIMIT $2)",
    "DELETE FROM blok_counters WHERE (counter_key, window_start_ms) IN (
        SELECT counter_key, window_start_ms FROM blok_counters
        WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= $1 LIMIT $2)",
    // 8 days too: told, or no workflow hears of them any more.
    "DELETE FROM blok_run_failures WHERE (run_id, kind) IN (
        SELECT run_id, kind FROM blok_run_failures
        WHERE at_ms <= CAST($1 AS BIGINT) - 691200000 LIMIT $2)",
    // 8 days, as the counts of the runs left out (`run_counts::KEPT_MS`).
    "DELETE FROM blok_run_durations WHERE (window_start_ms, workflow_id) IN (
        SELECT window_start_ms, workflow_id FROM blok_run_durations
        WHERE window_start_ms <= CAST($1 AS BIGINT) - 691200000 LIMIT $2)",
    // What a run used on AI models: 32 days. By day: 400, so a year compares with the last one.
    "DELETE FROM blok_ai_run_usage WHERE (run_id, model) IN (
        SELECT run_id, model FROM blok_ai_run_usage
        WHERE at_ms <= CAST($1 AS BIGINT) - 2764800000 LIMIT $2)",
    "DELETE FROM blok_ai_usage WHERE (day_ms, workflow_id, node, model, connection) IN (
        SELECT day_ms, workflow_id, node, model, connection FROM blok_ai_usage
        WHERE day_ms <= CAST($1 AS BIGINT) - 34560000000 LIMIT $2)",
    "DELETE FROM blok_studio_sessions WHERE session_hash IN (
        SELECT session_hash FROM blok_studio_sessions WHERE expires_at_ms <= $1 LIMIT $2)",
    "DELETE FROM blok_studio_failures WHERE (caller, window_ms) IN (
        SELECT caller, window_ms FROM blok_studio_failures
        WHERE window_ms <= CAST($1 AS BIGINT) - 86400000 LIMIT $2)",
    // An answer nobody came back for, after a day: whoever asked is gone.
    "DELETE FROM blok_studio_asks WHERE id IN (
        SELECT id FROM blok_studio_asks
        WHERE at_ms <= CAST($1 AS BIGINT) - 86400000 LIMIT $2)",
    "DELETE FROM blok_studio_apps WHERE instance IN (
        SELECT instance FROM blok_studio_apps
        WHERE until_ms <= CAST($1 AS BIGINT) - 86400000 LIMIT $2)",
    // Who did what in Studio: 400 days, as the use of AI by day.
    "DELETE FROM blok_studio_acts WHERE id IN (
        SELECT id FROM blok_studio_acts
        WHERE at_ms <= CAST($1 AS BIGINT) - 34560000000 LIMIT $2)",
];

/// Rows of each kind one batch deletes, each kind in its own short transaction.
pub const RETENTION_BATCH: u64 = 500;

/// How often a replica tries to run a pass, and how long its lease on the pass lasts.
const PERIOD: Duration = Duration::from_mins(10);
const FIRST_PASS_AFTER: Duration = Duration::from_secs(5);
const LEASE_MS: u64 = 60_000;
const LEASE: (&str, &str) = ("blok.retention", "pass");

/// How long a replica keeps what a project no longer needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionAges {
    /// Finished runs with everything of theirs, unused plans and jobs that ran; `None` keeps them.
    pub runs: Option<Duration>,
    /// Traces alone, when they go before their runs (BLOK-242); `None`: they go with their run.
    pub traces: Option<Duration>,
    /// Traces of runs that kept no journal and succeeded, when they go before the others;
    /// `None`: they go with the rest.
    pub plain: Option<Duration>,
}

/// Rows one retention step or pass deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub runs: u64,
    pub traces: u64,
    pub plans: u64,
    pub idempotency: u64,
    /// Jobs that ran, and leases past their end.
    pub jobs: u64,
}

impl RetentionReport {
    fn add(&mut self, other: Self) {
        self.runs += other.runs;
        self.traces += other.traces;
        self.plans += other.plans;
        self.idempotency += other.idempotency;
        self.jobs += other.jobs;
    }

    /// Whether a kind filled its batch, so more may be left.
    fn full(&self) -> bool {
        let kinds = [
            self.runs,
            self.traces,
            self.plans,
            self.idempotency,
            self.jobs,
        ];
        kinds.iter().any(|n| *n >= RETENTION_BATCH)
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl SqlStore {
    /// Deletes everything older than `cutoff_ms` (idempotency rows: expired at `now_ms`), batch
    /// after batch, until nothing is left.
    pub async fn retention_pass(
        &self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> Result<RetentionReport, BlokError> {
        let mut total = RetentionReport::default();
        loop {
            let step = self.retention_step(cutoff_ms, now_ms).await?;
            total.add(step);
            if !step.full() {
                return Ok(total);
            }
        }
    }

    /// One batch of each kind, each in its own transaction.
    pub async fn retention_step(
        &self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> Result<RetentionReport, BlokError> {
        let cutoff = to_i64(cutoff_ms);
        let runs = self
            .delete_batch(&finished_runs(self.is_postgres), cutoff, RUN_TABLES)
            .await?;
        // A durable run's trace went with its run; these are runs with no journal row.
        let traces = self
            .delete_batch(UNJOURNALED_TRACES, cutoff, RUN_TABLES)
            .await?;
        let outside = self.delete_rows(OLD_OUTSIDE_SPANS, cutoff).await?;
        Ok(RetentionReport {
            runs,
            traces: traces + outside,
            plans: self.delete_unused_plans(cutoff).await?,
            idempotency: self.delete_expired_idempotency(to_i64(now_ms)).await?,
            jobs: self.delete_rows(COMPLETED_JOBS, cutoff).await?
                + self.delete_rows(EXPIRED_LEASES, to_i64(now_ms)).await?,
        })
    }

    /// One batch of traces older than `cutoff_ms`, whose runs ended but stay, and of outside spans.
    pub async fn trace_retention_step(&self, cutoff_ms: u64) -> Result<RetentionReport, BlokError> {
        let cutoff = to_i64(cutoff_ms);
        let traces = self
            .delete_batch(&old_traces(), cutoff, TRACE_TABLES)
            .await?;
        let outside = self.delete_rows(OLD_OUTSIDE_SPANS, cutoff).await?;
        Ok(RetentionReport {
            traces: traces + outside,
            ..RetentionReport::default()
        })
    }

    /// One batch of traces older than `cutoff_ms` of runs that kept no journal and succeeded.
    pub async fn plain_trace_retention_step(
        &self,
        cutoff_ms: u64,
    ) -> Result<RetentionReport, BlokError> {
        let traces = self
            .delete_batch(PLAIN_TRACES, to_i64(cutoff_ms), TRACE_TABLES)
            .await?;
        Ok(RetentionReport {
            traces,
            ..RetentionReport::default()
        })
    }

    /// Runs `delete` (which returns the run ids it deleted) and deletes their rows in
    /// `tables`, in one transaction.
    async fn delete_batch(
        &self,
        delete: &str,
        cutoff: i64,
        tables: &[&str],
    ) -> Result<u64, BlokError> {
        let err = |e: sqlx::Error| map_sql_err("retention.delete", &e);
        let mut conn = self.conn().await?;
        let mut tx = sqlx::Connection::begin(&mut *conn).await.map_err(err)?;
        let ids: Vec<String> = sqlx::query_scalar(AssertSqlSafe(delete))
            .bind(cutoff)
            .bind(to_i64(RETENTION_BATCH))
            .fetch_all(&mut *tx)
            .await
            .map_err(err)?;
        if !ids.is_empty() {
            delete_run_rows(&mut tx, tables, &ids).await?;
        }
        tx.commit().await.map_err(err)?;
        Ok(u64::try_from(ids.len()).unwrap_or(u64::MAX))
    }

    /// One batch of `delete` (`$1` the cutoff, `$2` the batch size); returns the rows it deleted.
    async fn delete_rows(&self, delete: &str, cutoff: i64) -> Result<u64, BlokError> {
        sqlx::query(AssertSqlSafe(delete))
            .bind(cutoff)
            .bind(to_i64(RETENTION_BATCH))
            .execute(&mut *self.conn().await?)
            .await
            .map(|done| done.rows_affected())
            .map_err(|e| map_sql_err("retention.rows", &e))
    }

    /// Plans no run references. The newest plan of each workflow stays, and an engine renews a plan
    /// it uses once a day (`Engine::store_plan`), so a replaced plan still in use is kept too.
    async fn delete_unused_plans(&self, cutoff: i64) -> Result<u64, BlokError> {
        sqlx::query(UNUSED_PLANS)
            .bind(cutoff)
            .bind(to_i64(RETENTION_BATCH))
            .execute(&mut *self.conn().await?)
            .await
            .map(|done| done.rows_affected())
            .map_err(|e| map_sql_err("retention.plans", &e))
    }

    /// Expired idempotency rows, and expired rows of the concurrency nodes, each table in its own
    /// statement.
    async fn delete_expired_idempotency(&self, now: i64) -> Result<u64, BlokError> {
        let mut total = 0;
        for delete in std::iter::once(EXPIRED_IDEMPOTENCY).chain(EXPIRED_KEYS.iter().copied()) {
            let deleted = sqlx::query(delete)
                .bind(now)
                .bind(to_i64(RETENTION_BATCH))
                .execute(&mut *self.conn().await?)
                .await
                .map(|done| done.rows_affected())
                .map_err(|e| map_sql_err("retention.idempotency", &e))?;
            total += deleted;
        }
        Ok(total)
    }

    /// Every `PERIOD`, the replica holding the retention lease deletes what is older than `ages`,
    /// so replicas under `serve --workers` take turns; `None` with no age set. Aborting the task rolls back the batch in
    /// flight.
    pub fn spawn_retention(&self, ages: RetentionAges) -> Option<tokio::task::JoinHandle<()>> {
        ages.runs.or(ages.traces).or(ages.plain)?;
        let store = self.clone();
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        let owner = format!("blok-retention-{:016x}", hasher.finish());
        Some(tokio::spawn(async move {
            tokio::time::sleep(FIRST_PASS_AFTER).await;
            loop {
                let pass = store.leased_pass(&owner, ages);
                if let Err(err) = rest().looking(pass).await {
                    eprintln!("[blok-retention] pass failed: {}", err.message);
                }
                rest().pause(PERIOD).await;
            }
        }))
    }

    async fn leased_pass(&self, owner: &str, ages: RetentionAges) -> Result<(), BlokError> {
        let started = Instant::now();
        let before = |now: u64, age: Duration| {
            now.saturating_sub(u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
        };
        let mut total = RetentionReport::default();
        loop {
            let now = now_ms();
            // Taken, then renewed before every step; another replica holding it skips the pass.
            if !self
                .acquire(LEASE.0, LEASE.1, 1, owner, LEASE_MS, now)
                .await?
            {
                return Ok(());
            }
            let mut step = RetentionReport::default();
            if let Some(age) = ages.runs {
                step = self.retention_step(before(now, age), now).await?;
            }
            // Read apart, so a full batch of either kind asks for another step.
            let mut more = step.full();
            if let Some(age) = ages.traces {
                let traces = self.trace_retention_step(before(now, age)).await?;
                more |= traces.full();
                step.add(traces);
            }
            if let Some(age) = ages.plain {
                let plain = self.plain_trace_retention_step(before(now, age)).await?;
                more |= plain.full();
                step.add(plain);
            }
            total.add(step);
            if !more {
                break;
            }
        }
        self.release(LEASE.0, LEASE.1, owner).await?;
        if !total.is_empty() {
            eprintln!(
                "[blok-retention] deleted {} runs, {} traces, {} plans and {} expired idempotency rows in {} ms",
                total.runs,
                total.traces,
                total.plans,
                total.idempotency,
                started.elapsed().as_millis()
            );
        }
        Ok(())
    }
}

/// Deletes a batch of finished runs older than `$1` and returns their ids. Postgres locks the rows
/// it picks, skipping one another transaction holds (an abandon in flight): the next pass takes
/// it. Repeating the status test outside would make SQLite search every finished run by status.
/// SQLite names the index: with no statistics it would search `idx_blok_runs_wakeup` by status,
/// reading every finished run to find the old ones.
fn finished_runs(postgres: bool) -> String {
    let (index, skip_locked) = if postgres {
        ("", " FOR UPDATE SKIP LOCKED")
    } else {
        (" INDEXED BY blok_runs_finished", "")
    };
    format!(
        "DELETE FROM blok_runs WHERE run_id IN (SELECT run_id FROM blok_runs{index}
         WHERE status IN {FINISHED} AND updated_at_ms < $1 LIMIT $2{skip_locked})
         RETURNING run_id"
    )
}

/// Deletes the rows of `ids` in every table of `tables`.
pub(crate) async fn delete_run_rows(
    conn: &mut AnyConnection,
    tables: &[&str],
    ids: &[String],
) -> Result<(), BlokError> {
    let list = (1..=ids.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ");
    for table in tables {
        let mut sql = format!("DELETE FROM {table} WHERE run_id IN ({list})");
        if *table == "blok_run_tags" {
            sql += " AND NOT EXISTS (SELECT 1 FROM blok_runs r
                WHERE r.run_id = blok_run_tags.run_id)";
        }
        let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
        for id in ids {
            query = query.bind(id);
        }
        query
            .execute(&mut *conn)
            .await
            .map_err(|e| map_sql_err("retention.run_rows", &e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use blok_engine::{ConcurrencyLeaseStore, SqlGateway, SqlStatement};
    use serde_json::{Value, json};

    use super::{
        COMPLETED_JOBS, EXPIRED_IDEMPOTENCY, EXPIRED_KEYS, LEASE, LEASE_MS, OLD_OUTSIDE_SPANS,
        PLAIN_TRACES, RetentionAges, UNJOURNALED_TRACES, UNUSED_PLANS, finished_runs, old_traces,
    };
    use crate::store::{SqlStore, now_ms};

    async fn sql(store: &SqlStore, text: &str) -> Vec<Value> {
        let st = SqlStatement {
            sql: text.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        let out = store.run(&[st]).await.unwrap();
        out[0].rows.iter().cloned().map(Value::Object).collect()
    }

    #[tokio::test]
    async fn a_replica_holding_the_lease_keeps_the_others_out() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        sql(
            &store,
            "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
                updated_at_ms) VALUES ('r1', 'wf@1', 'completed', '{}', 1, 1)",
        )
        .await;
        let count = "SELECT COUNT(*) AS n FROM blok_runs";
        let (scope, key) = LEASE;
        let now = now_ms();
        assert!(
            store
                .acquire(scope, key, 1, "other", LEASE_MS, now)
                .await
                .unwrap()
        );
        let ages = RetentionAges {
            runs: Some(std::time::Duration::from_hours(1)),
            traces: None,
            plain: None,
        };
        store.leased_pass("me", ages).await.unwrap();
        assert_eq!(sql(&store, count).await, [json!({ "n": 1 })]);
        store.release(scope, key, "other").await.unwrap();
        store.leased_pass("me", ages).await.unwrap();
        assert_eq!(sql(&store, count).await, [json!({ "n": 0 })]);
        assert_eq!(
            store.active_count(scope, key, now).await.unwrap(),
            0,
            "released"
        );
    }

    /// CLOUD-15: outside spans go once they were received before the cutoff.
    #[tokio::test]
    async fn retention_deletes_outside_spans_received_before_the_age() {
        use blok_engine::{ExternalSpan, TraceStore};
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        let span = |id: &str, received_at_ms: u64| ExternalSpan {
            trace_id: "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
            span_id: id.to_owned(),
            parent_span_id: None,
            service: "inventory".to_owned(),
            name: "GET /stock".to_owned(),
            kind: 2,
            start_unix_nano: 1,
            end_unix_nano: 2,
            status_code: 0,
            status_message: None,
            attributes: serde_json::Map::new(),
            received_at_ms,
        };
        let spans = [span("aaaaaaaaaaaaaaaa", 10), span("bbbbbbbbbbbbbbbb", 100)];
        store.save_external_spans(&spans).await.unwrap();
        let report = store.retention_pass(50, 50).await.unwrap();
        assert_eq!(report.traces, 1);
        let left = store
            .external_spans("4bf92f3577b34da6a3ce929d0e0e4736", 10)
            .await
            .unwrap();
        assert_eq!(left, [spans[1].clone()]);
    }

    /// Every batch searches an index; none scans a table that grows with traffic.
    #[tokio::test]
    async fn sqlite_retention_reads_through_indexes() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        for (text, index) in [
            (finished_runs(false).as_str(), "blok_runs_finished"),
            (UNJOURNALED_TRACES, "idx_blok_trace_runs_started"),
            (PLAIN_TRACES, "idx_blok_trace_runs_started"),
            (old_traces().as_str(), "idx_blok_trace_runs_started"),
            (OLD_OUTSIDE_SPANS, "blok_trace_external_spans_age"),
            (UNUSED_PLANS, "blok_runs_plan"),
            (COMPLETED_JOBS, "blok_dispatch_completed"),
            (EXPIRED_IDEMPOTENCY, "idx_blok_idempotency_exp"),
            (EXPIRED_KEYS[0], "blok_locks_expiry"),
            (EXPIRED_KEYS[1], "blok_limits_expiry"),
            (EXPIRED_KEYS[2], "blok_once_expiry"),
            (EXPIRED_KEYS[3], "blok_counters_expiry"),
            (EXPIRED_KEYS[4], "blok_run_failures_at"),
            (EXPIRED_KEYS[5], "sqlite_autoindex_blok_run_durations_1"),
            (EXPIRED_KEYS[6], "blok_ai_run_usage_at"),
            (EXPIRED_KEYS[7], "sqlite_autoindex_blok_ai_usage_1"),
        ] {
            let text = text.replace("$1", "5").replace("$2", "500");
            let plan: Vec<String> = sql(&store, &format!("EXPLAIN QUERY PLAN {text}"))
                .await
                .iter()
                .map(|row| row["detail"].as_str().unwrap().to_owned())
                .collect();
            assert!(plan.iter().any(|d| d.contains(index)), "{index}: {plan:?}");
            // Only the plans table, one row per workflow version, is read whole.
            assert!(
                plan.iter().all(|d| !d.contains("idx_blok_runs_wakeup")
                    && (!d.starts_with("SCAN") || d == "SCAN p")),
                "{plan:?}"
            );
        }
    }
}
