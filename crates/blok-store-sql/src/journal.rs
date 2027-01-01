//! Port 1/6: `RunJournal` implementation over `SqlStore` (SQLite + PostgreSQL).

use std::collections::{BTreeMap, HashSet};

use async_trait::async_trait;
use blok_domain::{BlokError, FailureKind};
use blok_engine::{
    CancelledRun, FAILED_FOR_GOOD, FailureEnd, Fence, NotedFailure, OverdueDeadline, RetryOf,
    RunAbandon, RunCancel, RunEvent, RunEventKind, RunFacts, RunFailure, RunJournal, RunLease,
    RunRecord, RunStatus, RunValues, Signal, SignalTarget, UndoEntry, jitter_permille,
    run_key_busy,
};
use serde_json::Value;
use sqlx::AssertSqlSafe;
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Connection, Row};

use crate::retention::FINISHED;
use crate::run_labels::{self, TagRow};
use crate::seal::{JournalSeal, Place, is_closed, opened, readable_runs, sealed};
use crate::store::{SqlStore, begin_write, from_i64, map_json_err, map_sql_err, to_i64};
use crate::wake_send::RUNS;

#[async_trait]
impl RunJournal for SqlStore {
    async fn tag_run(
        &self,
        run_id: &str,
        tags: &BTreeMap<String, String>,
    ) -> Result<(), BlokError> {
        let rows: Vec<TagRow<'_>> = (tags.iter())
            .map(|(name, value)| (run_id, &**name, &**value, 0))
            .collect();
        let mut conn = self.conn().await?;
        run_labels::replace(&mut conn, &rows)
            .await
            .map_err(|e| map_sql_err("tag_run", &e))
    }

    async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError> {
        // A resumed run takes the lease unless a live holder has it (the claim that resumed it).
        let free = "(blok_runs.lease_until_ms IS NULL OR blok_runs.lease_until_ms <= EXCLUDED.updated_at_ms)";
        // A run its caller retries (a queue job, a stream record: no claim of its own) is started
        // again by the next delivery, so its row need not reach the disk before its first step.
        let flush = if record.lease.next_at_ms.is_none() {
            self.no_flush()
        } else {
            "NULL"
        };
        let suffix = "ON CONFLICT (run_id) DO UPDATE SET
                plan_hash = COALESCE(blok_runs.plan_hash, EXCLUDED.plan_hash),
                status = CASE WHEN blok_runs.status = 'unwinding'
                        OR blok_runs.cancel_at_ms IS NOT NULL THEN 'unwinding'
                    ELSE 'running' END,
                wakeup_step_key = NULL,
                wakeup_at_ms = NULL,
                waited_ms = blok_runs.waited_ms + CASE WHEN blok_runs.status = 'waiting'
                    THEN EXCLUDED.updated_at_ms - blok_runs.updated_at_ms ELSE 0 END,
                updated_at_ms = EXCLUDED.updated_at_ms,
                owner = CASE WHEN {FREE} THEN EXCLUDED.owner ELSE blok_runs.owner END,
                generation = CASE WHEN {FREE} THEN blok_runs.generation + 1
                    ELSE blok_runs.generation END,
                attempt = CASE WHEN {FREE} THEN blok_runs.attempt + 1 ELSE blok_runs.attempt END,
                lease_until_ms = CASE WHEN {FREE} THEN EXCLUDED.lease_until_ms
                    ELSE blok_runs.lease_until_ms END,
                next_at_ms = CASE WHEN {FREE} THEN EXCLUDED.next_at_ms ELSE blok_runs.next_at_ms END
             WHERE blok_runs.status <> 'cancelled'
             RETURNING owner, generation, attempt, lease_until_ms, next_at_ms, {FLUSH}"
            .replace("{FREE}", free)
            .replace("{FLUSH}", flush);
        let row = self.insert_run(record, &suffix).await?;
        // The one row an upsert leaves alone: a stopped run never starts again (BLOK-416).
        let row = row.ok_or_else(|| BlokError::run_cancelled(&record.run_id))?;
        decode_lease(&row)
    }

    async fn start_child(&self, record: &RunRecord) -> Result<bool, BlokError> {
        let row = self
            .insert_run(record, "ON CONFLICT (run_id) DO NOTHING RETURNING run_id")
            .await?;
        Ok(row.is_some())
    }

    async fn put_plan(
        &self,
        plan_hash: &str,
        workflow_id: &str,
        plan_json: &str,
    ) -> Result<(), BlokError> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        sqlx::query(
            "INSERT INTO blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (plan_hash) DO UPDATE SET created_at_ms = EXCLUDED.created_at_ms
             WHERE blok_workflow_plans.created_at_ms < EXCLUDED.created_at_ms - 86400000",
        )
        .bind(plan_hash)
        .bind(workflow_id)
        .bind(plan_json)
        .bind(now_ms)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("put_plan", &e))?;
        Ok(())
    }

    async fn get_plan(&self, plan_hash: &str) -> Result<Option<String>, BlokError> {
        sqlx::query_scalar("SELECT ir_json FROM blok_workflow_plans WHERE plan_hash = $1")
            .bind(plan_hash)
            .fetch_optional(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("get_plan", &e))
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {RUN_COLUMNS} FROM blok_runs WHERE run_id = $1"
        )))
        .bind(run_id)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("get_run", &e))?;
        row.as_ref()
            .map(|row| decode_run_row(row, self.seal()))
            .transpose()
    }

    async fn complete_run(
        &self,
        fence: &Fence,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let end = RunEnd {
            status,
            output: output
                .map(|v| sealed_json(self.seal(), &Place::of_run(&fence.run_id, OUTPUT), v))
                .transpose()?,
            error,
            updated_at_ms,
        };
        finish_run(&mut *self.conn().await?, fence, &end, self.is_postgres).await
    }

    async fn complete_run_with_steps(
        &self,
        fence: &Fence,
        steps: &[(String, Value)],
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let end = RunEnd {
            status,
            output: output
                .map(|v| sealed_json(self.seal(), &Place::of_run(&fence.run_id, OUTPUT), v))
                .transpose()?,
            error,
            updated_at_ms,
        };
        let rows = step_rows(self.seal(), &fence.run_id, steps)?;
        let mut conn = self.conn().await?;
        // Postgres: the last steps and the run's end in one statement, one round trip.
        if self.is_postgres && !rows.is_empty() && rows.len() <= STEP_ROWS {
            return insert_steps(&mut conn, fence, &rows, Some(&end), false).await;
        }
        for chunk in rows.chunks(STEP_ROWS) {
            insert_steps(&mut conn, fence, chunk, None, self.is_postgres).await?;
        }
        finish_run(&mut conn, fence, &end, self.is_postgres).await
    }

    async fn get_step(&self, run_id: &str, step_key: &str) -> Result<Option<Value>, BlokError> {
        let row = sqlx::query(
            "SELECT output_json FROM blok_run_steps WHERE run_id = $1 AND step_key = $2",
        )
        .bind(run_id)
        .bind(step_key)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("get_step", &e))?;
        match row {
            None => Ok(None),
            Some(r) => {
                let raw: String = r
                    .try_get("output_json")
                    .map_err(|e| map_sql_err("get_step.row", &e))?;
                let raw = opened(self.seal(), &Place::of_step(run_id, step_key), raw)?;
                let val = serde_json::from_str(&raw).map_err(|e| map_json_err("get_step", &e))?;
                Ok(Some(val))
            }
        }
    }

    async fn finished_steps(
        &self,
        run_id: &str,
        max_bytes: u64,
    ) -> Result<Vec<(String, Value)>, BlokError> {
        let max = i64::try_from(max_bytes).unwrap_or(i64::MAX);
        let mut conn = self.conn().await?;
        crate::forget::finished(&mut conn, self.seal(), run_id, max, self.is_postgres).await
    }

    async fn save_step(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        let place = Place::of_step(&fence.run_id, step_key);
        let output_json = sealed_json(self.seal(), &place, output)?;
        let rows = [(step_key, output_json)];
        insert_steps(
            &mut *self.conn().await?,
            fence,
            &rows,
            None,
            self.is_postgres,
        )
        .await
    }

    async fn save_steps(&self, fence: &Fence, steps: &[(String, Value)]) -> Result<(), BlokError> {
        let rows = step_rows(self.seal(), &fence.run_id, steps)?;
        let mut conn = self.conn().await?;
        // No transaction: rows go oldest first, so a step with effects is never stored before
        // the inputs it used, and a crash between statements only leaves results to reuse.
        for chunk in rows.chunks(STEP_ROWS) {
            insert_steps(&mut conn, fence, chunk, None, self.is_postgres).await?;
        }
        Ok(())
    }

    async fn record_undo(
        &self,
        fence: &Fence,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError> {
        let mut conn = self.conn().await?;
        let undo = (
            step_key,
            undo_json(self.seal(), &fence.run_id, step_key, payload)?,
        );
        insert_undo(&mut conn, self.is_postgres, fence, undo).await
    }

    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError> {
        let rows = sqlx::query(
            "SELECT seq, step_key, payload_json
             FROM blok_run_undos WHERE run_id = $1 ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("list_undos", &e))?;
        rows.iter()
            .map(|r| {
                let seq: i64 = r
                    .try_get("seq")
                    .map_err(|e| map_sql_err("list_undos.seq", &e))?;
                let step_key: String = r
                    .try_get("step_key")
                    .map_err(|e| map_sql_err("list_undos.step_key", &e))?;
                let raw: String = r
                    .try_get("payload_json")
                    .map_err(|e| map_sql_err("list_undos.payload", &e))?;
                let raw = opened(self.seal(), &undo_place(run_id, &step_key), raw)?;
                let payload =
                    serde_json::from_str(&raw).map_err(|e| map_json_err("list_undos", &e))?;
                Ok(UndoEntry {
                    seq: from_i64(seq),
                    step_key,
                    payload,
                })
            })
            .collect()
    }

    async fn schedule_wakeup(
        &self,
        fence: &Fence,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
        events: &[String],
    ) -> Result<(), BlokError> {
        let mut conn = self.conn().await?;
        let done = sqlx::query(
            "UPDATE blok_runs
             SET status = CASE WHEN cancel_at_ms IS NULL THEN 'waiting' ELSE 'unwinding' END,
                 wakeup_step_key = $1, wakeup_at_ms = $2, updated_at_ms = $3,
                 next_at_ms = CASE WHEN cancel_at_ms IS NULL THEN $2 ELSE $3 END,
                 owner = NULL, lease_until_ms = NULL, attempt = 0
             WHERE run_id = $4 AND generation = $5 RETURNING next_at_ms",
        )
        .bind(step_key)
        .bind(wakeup_at_ms.map(to_i64))
        .bind(to_i64(updated_at_ms))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| map_sql_err("schedule_wakeup", &e))?;
        fenced(u64::from(done.is_some()), fence)?;
        let next: Option<i64> = done.and_then(|row| row.try_get("next_at_ms").ok().flatten());
        self.announce_run(next.map(from_i64));
        if events.is_empty() {
            return Ok(());
        }
        // The compare-and-set, as its own statement so it sees every signal committed by now: a
        // signal still in flight holds the run's row, so it lands after this and wakes the run.
        let names: Vec<String> = (0..events.len()).map(|i| format!("${}", i + 4)).collect();
        let sql = format!(
            "UPDATE blok_runs SET next_at_ms = $1
             WHERE run_id = $2 AND generation = $3 AND status = 'waiting' AND EXISTS (
                 SELECT 1 FROM blok_run_signals s
                 WHERE s.run_id = $2 AND s.taken_by IS NULL AND s.name IN ({}))",
            names.join(", ")
        );
        let mut query = sqlx::query(AssertSqlSafe(sql))
            .bind(to_i64(updated_at_ms))
            .bind(&fence.run_id)
            .bind(to_i64(fence.generation));
        for event in events {
            query = query.bind(event);
        }
        let signalled = query
            .execute(&mut *conn)
            .await
            .map_err(|e| map_sql_err("schedule_wakeup.signals", &e))?;
        if signalled.rows_affected() > 0 {
            self.announce(RUNS);
        }
        Ok(())
    }

    async fn signal(
        &self,
        target: &SignalTarget,
        name: &str,
        payload: &Value,
        dedupe_key: &str,
        at_ms: u64,
    ) -> Result<String, BlokError> {
        let (column, id) = match target {
            SignalTarget::Run(id) => ("run_id", id),
            SignalTarget::Key(key) => ("run_key", key),
        };
        let mut conn = self.conn().await?;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| map_sql_err("signal.begin", &e))?;
        // Holds the run's row until commit, so a suspension in flight sees this signal.
        let held = sqlx::query(AssertSqlSafe(format!(
            "UPDATE blok_runs SET updated_at_ms = updated_at_ms
             WHERE {column} = $1 AND status IN ('running', 'waiting')
             RETURNING run_id, status"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_sql_err("signal.run", &e))?;
        // By key, asked with the open run's row held: the run it follows has ended, so what that
        // run took is committed (BLOK-227).
        if held.is_none() || matches!(target, SignalTarget::Key(_)) {
            let known = signaled_run(&mut tx, target, dedupe_key).await?;
            if let Some(run_id) = known {
                tx.commit()
                    .await
                    .map_err(|e| map_sql_err("signal.commit", &e))?;
                return Ok(run_id);
            }
        }
        let held = held.ok_or_else(|| target.not_found())?;
        let text = |col: &str| -> Result<String, BlokError> {
            held.try_get(col).map_err(|e| map_sql_err("signal.run", &e))
        };
        let (run_id, status) = (text("run_id")?, text("status")?);
        let payload_json = sealed_json(self.seal(), &signal_place(&run_id, name), payload)?;
        let landed = sqlx::query(
            "INSERT INTO blok_run_signals (run_id, dedupe_key, name, payload_json, at_ms)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (run_id, dedupe_key) DO NOTHING",
        )
        .bind(&run_id)
        .bind(dedupe_key)
        .bind(name)
        .bind(payload_json)
        .bind(to_i64(at_ms))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("signal.insert", &e))?
        .rows_affected();
        let wakes = landed > 0 && status == "waiting";
        if wakes {
            sqlx::query("UPDATE blok_runs SET next_at_ms = $1 WHERE run_id = $2")
                .bind(to_i64(at_ms))
                .bind(&run_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| map_sql_err("signal.wake", &e))?;
        }
        tx.commit()
            .await
            .map_err(|e| map_sql_err("signal.commit", &e))?;
        if wakes {
            self.announce(RUNS);
        }
        Ok(run_id)
    }

    async fn take_signal(
        &self,
        fence: &Fence,
        name: &str,
        step_key: &str,
    ) -> Result<Option<Signal>, BlokError> {
        let mut conn = self.conn().await?;
        // The signal this wait took before: a replay reads it again.
        let taken = sqlx::query(
            "SELECT payload_json, at_ms FROM blok_run_signals WHERE run_id = $1 AND taken_by = $2",
        )
        .bind(&fence.run_id)
        .bind(step_key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| map_sql_err("take_signal.taken", &e))?;
        let row = match taken {
            Some(row) => Some(row),
            None => sqlx::query(
                "UPDATE blok_run_signals SET taken_by = $2
                 WHERE run_id = $1 AND taken_by IS NULL AND dedupe_key = (
                     SELECT dedupe_key FROM blok_run_signals
                     WHERE run_id = $1 AND name = $3 AND taken_by IS NULL
                     ORDER BY at_ms, dedupe_key LIMIT 1)
                   AND EXISTS (SELECT 1 FROM blok_runs WHERE run_id = $1 AND generation = $4)
                 RETURNING payload_json, at_ms",
            )
            .bind(&fence.run_id)
            .bind(step_key)
            .bind(name)
            .bind(to_i64(fence.generation))
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| map_sql_err("take_signal", &e))?,
        };
        let Some(row) = row else {
            check_fence(&mut conn, fence).await?;
            return Ok(None);
        };
        signal_of(&row, self.seal(), &fence.run_id, name).map(Some)
    }

    async fn taken_signals(&self, run_id: &str) -> Result<Vec<(String, Signal)>, BlokError> {
        let rows = sqlx::query(
            "SELECT name, taken_by, payload_json, at_ms FROM blok_run_signals
             WHERE run_id = $1 AND taken_by IS NOT NULL ORDER BY at_ms, dedupe_key",
        )
        .bind(run_id)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("taken_signals", &e))?;
        let text = |row: &AnyRow, column: &str| -> Result<String, BlokError> {
            row.try_get(column)
                .map_err(|e| map_sql_err("taken_signals.row", &e))
        };
        rows.iter()
            .map(|row| {
                let signal = signal_of(row, self.seal(), run_id, &text(row, "name")?)?;
                Ok((text(row, "taken_by")?, signal))
            })
            .collect()
    }

    async fn claim_runs(
        &self,
        worker: &str,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
    ) -> Result<Vec<RunRecord>, BlokError> {
        // SQLite has one writer, so the statement alone is atomic; Postgres skips rows another
        // claim holds. shortcut: one jitter per claim, not per row; per row needs dialect SQL.
        self.promote_queued(now_ms).await?;
        let lock = if self.is_postgres {
            "FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let readable = readable_runs(self.seal(), "due");
        let sql = format!(
            "UPDATE blok_runs SET
                owner = $1, lease_until_ms = $3, generation = generation + 1,
                attempt = attempt + 1, updated_at_ms = $2,
                waited_ms = waited_ms + CASE WHEN status = 'waiting'
                    THEN $2 - updated_at_ms ELSE 0 END,
                status = CASE WHEN status = 'unwinding' OR cancel_at_ms IS NOT NULL
                    THEN 'unwinding' ELSE 'running' END,
                next_at_ms = $2 + (CASE WHEN attempt >= 9 THEN 600000
                    ELSE CAST(1000 AS BIGINT) << CAST(attempt + 1 AS INTEGER) END) * $4 / 1000
             WHERE run_id IN (
                SELECT due.run_id FROM blok_runs due
                WHERE due.status IN ('running', 'waiting', 'unwinding') AND due.next_at_ms <= $2
                  AND (due.lease_until_ms IS NULL OR due.lease_until_ms <= $2)
                  AND {readable}
                ORDER BY due.next_at_ms, due.run_id LIMIT $5 {lock})
             RETURNING {RUN_COLUMNS}"
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(worker)
            .bind(to_i64(now_ms))
            .bind(to_i64(now_ms.saturating_add(lease_ms)))
            .bind(to_i64(jitter_permille()))
            .bind(i64::from(limit))
            .fetch_all(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("claim_runs", &e))?;
        rows.iter()
            .map(|row| decode_run_row(row, self.seal()))
            .collect()
    }

    async fn renew_lease(&self, fence: &Fence, until_ms: u64) -> Result<bool, BlokError> {
        let done = sqlx::query(
            "UPDATE blok_runs SET lease_until_ms = $1
             WHERE run_id = $2 AND generation = $3 AND status IN ('running', 'unwinding')",
        )
        .bind(to_i64(until_ms))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("renew_lease", &e))?;
        Ok(done.rows_affected() > 0)
    }

    async fn release_run(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
        not_before_ms: Option<u64>,
    ) -> Result<(), BlokError> {
        // A run its caller retries has no `next_at_ms`, and keeps none.
        let done = sqlx::query(
            "UPDATE blok_runs SET owner = NULL, lease_until_ms = NULL,
                 error_text = CASE WHEN cancel_at_ms IS NULL THEN $1 ELSE error_text END,
                 status = CASE WHEN cancel_at_ms IS NULL THEN status ELSE 'unwinding' END,
                 updated_at_ms = $2,
                 next_at_ms = CASE WHEN next_at_ms IS NULL THEN NULL
                     WHEN cancel_at_ms IS NOT NULL THEN $2
                     WHEN next_at_ms < $5 THEN $5 ELSE next_at_ms END
             WHERE run_id = $3 AND generation = $4 RETURNING next_at_ms",
        )
        .bind(error)
        .bind(to_i64(updated_at_ms))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .bind(not_before_ms.map(to_i64))
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("release_run", &e))?;
        fenced(u64::from(done.is_some()), fence)?;
        let next: Option<i64> = done.and_then(|row| row.try_get("next_at_ms").ok().flatten());
        self.announce_run(next.map(from_i64));
        Ok(())
    }

    async fn redact_finished_input(&self, run_id: &str, input: &Value) -> Result<(), BlokError> {
        let input_json = sealed_json(self.seal(), &Place::of_run(run_id, INPUT), input)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE blok_runs SET input_json = $1
             WHERE run_id = $2 AND status IN {FINISHED}"
        )))
        .bind(input_json)
        .bind(run_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("redact_finished_input", &e))?;
        Ok(())
    }

    async fn stored_values(&self, run_id: &str) -> Result<RunValues, BlokError> {
        crate::forget::stored(&mut *self.conn().await?, self.seal(), run_id).await
    }

    async fn redact_finished(&self, run_id: &str, values: &RunValues) -> Result<(), BlokError> {
        let mut conn = self.conn().await?;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| map_sql_err("redact_finished.begin", &e))?;
        crate::forget::replace(&mut tx, self.seal(), run_id, values).await?;
        tx.commit()
            .await
            .map_err(|e| map_sql_err("redact_finished.commit", &e))
    }

    async fn append_event(&self, event: &RunEvent) -> Result<(), BlokError> {
        let mut conn = self.conn().await?;
        insert_event(&mut conn, event, self.is_postgres, true).await
    }

    async fn start_step(
        &self,
        steps: &[(String, Value)],
        event: &RunEvent,
        flush: bool,
    ) -> Result<(), BlokError> {
        let rows = step_rows(self.seal(), &event.run_id, steps)?;
        let mut conn = self.conn().await?;
        if self.is_postgres && rows.len() <= STEP_ROWS {
            let flush = if flush { "NULL" } else { self.no_flush() };
            return insert_start(&mut conn, event, &rows, flush).await;
        }
        if rows.is_empty() {
            return insert_event(&mut conn, event, self.is_postgres, true).await;
        }
        // One commit for all of it, which on SQLite is most of the cost.
        let mut tx = begin_write(&mut conn, self.is_postgres)
            .await
            .map_err(|e| map_sql_err("start_step.begin", &e))?;
        let fence = event_fence(event);
        for chunk in rows.chunks(STEP_ROWS) {
            insert_steps(&mut tx, &fence, chunk, None, self.is_postgres).await?;
        }
        insert_event(&mut tx, event, self.is_postgres, true).await?;
        tx.commit()
            .await
            .map_err(|e| map_sql_err("start_step.commit", &e))
    }

    async fn list_events(&self, run_id: &str) -> Result<Vec<RunEvent>, BlokError> {
        let rows = sqlx::query(
            "SELECT generation, step_key, kind, at_ms, detail FROM (
                 SELECT generation, step_key, kind, at_ms, detail FROM blok_run_events
                 WHERE run_id = $1
                 UNION ALL
                 SELECT generation, step_key, 'succeeded', at_ms, NULL FROM blok_run_steps
                 WHERE run_id = $1 AND at_ms IS NOT NULL
             ) AS events
             ORDER BY at_ms, generation, CASE kind WHEN 'started' THEN 0 WHEN 'undo_started' THEN 2
                 WHEN 'undo_finished' THEN 3 WHEN 'undo_failed' THEN 3 ELSE 1 END",
        )
        .bind(run_id)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("list_events", &e))?;
        rows.iter().map(|row| decode_event(run_id, row)).collect()
    }

    async fn begin_unwind(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let done = sqlx::query(
            "UPDATE blok_runs SET status = 'unwinding', error_text = $1, updated_at_ms = $2
             WHERE run_id = $3 AND generation = $4",
        )
        .bind(error)
        .bind(to_i64(updated_at_ms))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("begin_unwind", &e))?;
        fenced(done.rows_affected(), fence)
    }

    async fn abandon_run(&self, run_id: &str, abandon: &RunAbandon) -> Result<bool, BlokError> {
        let done = sqlx::query(
            "UPDATE blok_runs SET status = 'abandoned', abandon_reason = $1, abandoned_by = $2,
                 abandoned_at_ms = $3, updated_at_ms = $3, next_at_ms = NULL
             WHERE run_id = $4 AND status IN ('stuck', 'failed')",
        )
        .bind(&abandon.reason)
        .bind(abandon.by.as_deref())
        .bind(to_i64(abandon.at_ms))
        .bind(run_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("abandon_run", &e))?;
        Ok(done.rows_affected() > 0)
    }

    async fn cancel_run(
        &self,
        target: &SignalTarget,
        cancel: &RunCancel,
        once: bool,
    ) -> Result<Vec<CancelledRun>, BlokError> {
        crate::cancel::cancel_run(self, target, cancel, once).await
    }

    async fn cancel_children(&self, run_id: &str, cancel: &RunCancel) -> Result<(), BlokError> {
        crate::cancel::cancel_children(self, run_id, cancel).await
    }

    async fn cancel_asked(&self, fence: &Fence) -> Result<bool, BlokError> {
        crate::cancel::cancel_asked(self, fence).await
    }

    async fn open_deadline(
        &self,
        fence: &Fence,
        step_key: &str,
        due_at_ms: u64,
    ) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_run_deadlines (run_id, step_key, due_at_ms) VALUES ($1, $2, $3)
             ON CONFLICT (run_id, step_key) DO NOTHING",
        )
        .bind(&fence.run_id)
        .bind(step_key)
        .bind(to_i64(due_at_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("open_deadline", &e))?;
        Ok(())
    }

    async fn close_deadline(&self, fence: &Fence, step_key: &str) -> Result<bool, BlokError> {
        let alerted: Option<Option<i64>> = sqlx::query_scalar(
            "DELETE FROM blok_run_deadlines WHERE run_id = $1 AND step_key = $2
             RETURNING alerted_at_ms",
        )
        .bind(&fence.run_id)
        .bind(step_key)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("close_deadline", &e))?;
        Ok(alerted.flatten().is_some())
    }

    async fn take_overdue_deadlines(
        &self,
        now_ms: u64,
        limit: u32,
    ) -> Result<Vec<OverdueDeadline>, BlokError> {
        let lock = if self.is_postgres {
            "FOR UPDATE OF d SKIP LOCKED"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE blok_run_deadlines SET alerted_at_ms = $1
             WHERE (run_id, step_key) IN (
                SELECT d.run_id, d.step_key FROM blok_run_deadlines d
                JOIN blok_runs r ON r.run_id = d.run_id
                WHERE d.alerted_at_ms IS NULL AND d.due_at_ms <= $1
                  AND r.status IN ('running', 'waiting', 'queued', 'unwinding')
                ORDER BY d.due_at_ms LIMIT $2 {lock})
             RETURNING run_id, step_key, due_at_ms"
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(to_i64(now_ms))
            .bind(i64::from(limit))
            .fetch_all(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("take_overdue_deadlines", &e))?;
        rows.iter()
            .map(|row| {
                let err = |e: sqlx::Error| map_sql_err("take_overdue_deadlines", &e);
                Ok(OverdueDeadline {
                    run_id: row.try_get("run_id").map_err(err)?,
                    step_key: row.try_get("step_key").map_err(err)?,
                    due_at_ms: from_i64(row.try_get("due_at_ms").map_err(err)?),
                })
            })
            .collect()
    }

    async fn note_failure(&self, failure: &RunFailure) -> Result<(), BlokError> {
        self.keep_failure(failure).await
    }

    async fn take_failures(
        &self,
        now_ms: u64,
        until_ms: u64,
        limit: u32,
    ) -> Result<Vec<NotedFailure>, BlokError> {
        self.lease_failures((now_ms, until_ms), limit).await
    }

    async fn settle_failures(
        &self,
        failures: &[(String, FailureKind)],
        end: FailureEnd,
    ) -> Result<(), BlokError> {
        self.end_failures(failures, end).await
    }

    async fn count_step_starts(
        &self,
        run_id: &str,
        step_key: &str,
        settled: &[String],
    ) -> Result<u32, BlokError> {
        let codes: Vec<String> = (3..settled.len() + 3).map(|n| format!("${n}")).collect();
        let did_nothing = if codes.is_empty() {
            String::new()
        } else {
            format!(
                " AND NOT EXISTS (SELECT 1 FROM blok_run_events f
                    WHERE f.run_id = s.run_id AND f.step_key = s.step_key
                      AND f.generation = s.generation AND f.kind = 'failed'
                      AND f.detail IN ({}))",
                codes.join(", ")
            )
        };
        // A generation the host stopped before the handler was called (BLOK-261).
        let not_run = " AND NOT EXISTS (SELECT 1 FROM blok_run_events n
                    WHERE n.run_id = s.run_id AND n.step_key = s.step_key
                      AND n.generation = s.generation AND n.kind = 'not_run')";
        let sql = format!(
            "SELECT COUNT(*) AS n FROM blok_run_events s
             WHERE s.run_id = $1 AND s.step_key = $2 AND s.kind = 'started'{did_nothing}{not_run}"
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(run_id).bind(step_key);
        for code in settled {
            query = query.bind(code);
        }
        let row = query
            .fetch_one(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("count_step_starts", &e))?;
        let n: i64 = row
            .try_get("n")
            .map_err(|e| map_sql_err("count_step_starts", &e))?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

impl SqlStore {
    /// Inserts a run's row; `suffix` says what a run with its id already there does.
    async fn insert_run(
        &self,
        record: &RunRecord,
        suffix: &str,
    ) -> Result<Option<AnyRow>, BlokError> {
        let place = |column| Place::of_run(&record.run_id, column);
        let json = |column, v: &Value| sealed_json(self.seal(), &place(column), v);
        let input_json = json(INPUT, &record.input)?;
        let output = record.output.as_ref();
        let output_json = output.map(|v| json(OUTPUT, v)).transpose()?;
        let auth_json = record
            .auth
            .as_ref()
            .map(|auth| {
                let text =
                    serde_json::to_string(auth).map_err(|e| map_json_err("start_run.auth", &e))?;
                sealed(self.seal(), &place(AUTH), text)
            })
            .transpose()?;
        let sql = format!(
            "INSERT INTO blok_runs
                (run_id, workflow_id, status, input_json, auth_json, output_json, error_text,
                 wakeup_step_key, wakeup_at_ms, created_at_ms, updated_at_ms, plan_hash,
                 owner, generation, attempt, lease_until_ms, next_at_ms, run_key, parent_run_id,
                 retry_of, retried_by, started_by, subject)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                 $18, $19, $20, $21, $22, $23)
             {suffix}"
        );
        let lease = &record.lease;
        // A sealed journal keeps who the caller was sealed.
        let subject = record.facts.subject.as_deref();
        let subject = subject.filter(|_| self.seal().is_none());
        let mut conn = self.conn().await?;
        let row = sqlx::query(AssertSqlSafe(sql))
            .bind(&record.run_id)
            .bind(&record.workflow_id)
            .bind(record.status.as_str())
            .bind(input_json)
            .bind(auth_json)
            .bind(output_json)
            .bind(record.error.as_deref())
            .bind(record.wakeup_step_key.as_deref())
            .bind(record.wakeup_at_ms.map(to_i64))
            .bind(to_i64(record.created_at_ms))
            .bind(to_i64(record.updated_at_ms))
            .bind(record.plan_hash.as_deref())
            .bind(lease.owner.as_deref())
            .bind(to_i64(lease.generation))
            .bind(to_i64(lease.attempt))
            .bind(lease.lease_until_ms.map(to_i64))
            .bind(lease.next_at_ms.map(to_i64))
            .bind(record.run_key.as_deref())
            .bind(record.parent_run_id.as_deref())
            .bind(record.retry_of.as_ref().map(|of| of.run_id.as_str()))
            .bind(record.retry_of.as_ref().and_then(|of| of.by.as_deref()))
            .bind(record.facts.started_by.as_deref())
            .bind(subject)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| start_run_error(record, &e))?;
        // The run is there: what it is about may come with its trace, and never stops it.
        let _ = insert_tags(&mut conn, record).await;
        drop(conn);
        if lease.owner.is_none() && record.status == RunStatus::Running {
            self.announce_run(lease.next_at_ms);
        }
        Ok(row)
    }

    /// Makes the oldest queued run of each key no open run holds `running` and due now
    /// (CLOUD-33). Two replicas promoting the same key at once: the open-key index refuses the
    /// second, which the next claim tries again.
    async fn promote_queued(&self, now_ms: u64) -> Result<(), BlokError> {
        let done = sqlx::query(
            "UPDATE blok_runs SET status = 'running', next_at_ms = $1, updated_at_ms = $1,
                waited_ms = $1 - created_at_ms
             WHERE run_id IN (
                SELECT q.run_id FROM blok_runs q
                WHERE q.status = 'queued'
                  AND q.run_id = (SELECT f.run_id FROM blok_runs f
                      WHERE f.status = 'queued' AND f.run_key = q.run_key
                      ORDER BY f.created_at_ms, f.run_id LIMIT 1)
                  AND NOT EXISTS (SELECT 1 FROM blok_runs o
                      WHERE o.run_key = q.run_key AND o.status IN ('running', 'waiting')))",
        )
        .bind(to_i64(now_ms))
        .execute(&mut *self.conn().await?)
        .await;
        match done {
            Ok(promoted) => {
                if promoted.rows_affected() > 0 {
                    self.announce(RUNS);
                }
                Ok(())
            }
            Err(sqlx::Error::Database(db)) if db.is_unique_violation() => Ok(()),
            Err(e) => Err(map_sql_err("promote_queued", &e)),
        }
    }
}

async fn insert_tags(conn: &mut AnyConnection, run: &RunRecord) -> Result<(), sqlx::Error> {
    let rows: Vec<TagRow<'_>> = (run.facts.tags.iter())
        .map(|(name, value)| (&*run.run_id, &**name, &**value, run.created_at_ms))
        .collect();
    run_labels::insert(conn, &rows).await
}

fn decode_event(run_id: &str, row: &AnyRow) -> Result<RunEvent, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("decode_event", &e);
    let kind: String = row.try_get("kind").map_err(err)?;
    Ok(RunEvent {
        run_id: run_id.to_owned(),
        generation: from_i64(row.try_get("generation").map_err(err)?),
        step_key: row.try_get("step_key").map_err(err)?,
        kind: RunEventKind::parse_str(&kind).ok_or_else(|| {
            BlokError::unexpected(format!("Unknown run event \"{kind}\"."), "store.sql")
        })?,
        at_ms: from_i64(row.try_get("at_ms").map_err(err)?),
        detail: row.try_get("detail").map_err(err)?,
    })
}

/// `Ok` when a fenced write changed its row; `lease_lost` when the generation moved on.
fn fenced(rows_affected: u64, fence: &Fence) -> Result<(), BlokError> {
    if rows_affected == 0 {
        return Err(BlokError::lease_lost(&fence.run_id, "store.sql"));
    }
    Ok(())
}

/// After an insert-or-ignore that stored fewer rows than it carried: the rows were there already
/// (`Ok`), or the fence no longer holds (`lease_lost`).
///
/// No row lock: an insert racing a claim may still land, and that is harmless, since the step or
/// event it records really happened and the first write wins. Updates re-check their row.
/// A run started on a key an unfinished run holds breaks the open-key index.
fn start_run_error(record: &RunRecord, e: &sqlx::Error) -> BlokError {
    match (&record.run_key, e) {
        (Some(key), sqlx::Error::Database(db)) if db.is_unique_violation() => {
            run_key_busy(key, "store.sql")
        }
        _ => map_sql_err("start_run", e),
    }
}

async fn check_fence(conn: &mut AnyConnection, fence: &Fence) -> Result<(), BlokError> {
    let generation: Option<i64> =
        sqlx::query_scalar("SELECT generation FROM blok_runs WHERE run_id = $1")
            .bind(&fence.run_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| map_sql_err("check_fence", &e))?;
    fenced(
        u64::from(generation.map(from_i64) == Some(fence.generation)),
        fence,
    )
}

/// A column's JSON text as its value.
fn decoded<T: serde::de::DeserializeOwned>(text: Option<&str>) -> Result<Option<T>, BlokError> {
    text.map(serde_json::from_str)
        .transpose()
        .map_err(|e| map_json_err("decode_run", &e))
}

/// The run that took this signal before, open or ended, so a sender that lost the first answer and
/// sends it again learns it was taken (BLOK-224). By key, the newest run of the key that holds it
/// (BLOK-225).
async fn signaled_run(
    conn: &mut AnyConnection,
    target: &SignalTarget,
    dedupe_key: &str,
) -> Result<Option<String>, BlokError> {
    let (sql, id) = match target {
        SignalTarget::Run(id) => (
            "SELECT run_id FROM blok_run_signals WHERE run_id = $1 AND dedupe_key = $2",
            id,
        ),
        SignalTarget::Key(key) => (
            "SELECT s.run_id FROM blok_run_signals s JOIN blok_runs r ON r.run_id = s.run_id
             WHERE r.run_key = $1 AND s.dedupe_key = $2
             ORDER BY r.created_at_ms DESC, r.run_id DESC LIMIT 1",
            key,
        ),
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .bind(dedupe_key)
        .fetch_optional(conn)
        .await
        .map_err(|e| map_sql_err("signal.known", &e))
}

/// The columns of a run that hold data, as their seal names them.
const INPUT: &str = "input";
const AUTH: &str = "auth";
pub(crate) const OUTPUT: &str = "output";

pub(crate) const fn undo_place<'a>(run_id: &'a str, step_key: &'a str) -> Place<'a> {
    Place {
        run_id,
        column: "undo",
        key: step_key,
    }
}

pub(crate) const fn signal_place<'a>(run_id: &'a str, name: &'a str) -> Place<'a> {
    Place {
        run_id,
        column: "signal",
        key: name,
    }
}

/// `value` as its column stores it.
pub(crate) fn sealed_json(
    seal: Option<&JournalSeal>,
    place: &Place<'_>,
    value: &Value,
) -> Result<String, BlokError> {
    let text = serde_json::to_string(value).map_err(|e| map_json_err("journal", &e))?;
    sealed(seal, place, text)
}

/// An undo's payload as `blok_run_undos` stores it.
pub(crate) fn undo_json(
    seal: Option<&JournalSeal>,
    run_id: &str,
    step_key: &str,
    payload: &Value,
) -> Result<String, BlokError> {
    sealed_json(seal, &undo_place(run_id, step_key), payload)
}

fn decode_run_row(row: &AnyRow, seal: Option<&JournalSeal>) -> Result<RunRecord, BlokError> {
    let opt_text = |col: &str| -> Result<Option<String>, BlokError> {
        row.try_get(col)
            .map_err(|e| map_sql_err(&format!("decode_run.{col}"), &e))
    };
    let int = |col: &str| -> Result<Option<i64>, BlokError> {
        row.try_get(col)
            .map_err(|e| map_sql_err(&format!("decode_run.{col}"), &e))
    };
    let count = |col: &str| int(col).map(|n| from_i64(n.unwrap_or_default()));
    let status_raw: String = row
        .try_get("status")
        .map_err(|e| map_sql_err("decode_run.status", &e))?;
    let status = RunStatus::parse_str(&status_raw).ok_or_else(|| {
        BlokError::unexpected(format!("Unknown run status \"{status_raw}\"."), "store.sql")
    })?;
    let run_id = opt_text("run_id")?.unwrap_or_default();
    let text = |col: &str, column| -> Result<Option<String>, BlokError> {
        opt_text(col)?
            .map(|raw| opened(seal, &Place::of_run(&run_id, column), raw))
            .transpose()
    };
    let input = decoded(text("input_json", INPUT)?.as_deref())?.unwrap_or_default();
    let auth = text("auth_json", AUTH)?.filter(|text| !is_closed(text));
    let auth = decoded(auth.as_deref())?;
    let output = decoded(text("output_json", OUTPUT)?.as_deref())?;
    Ok(RunRecord {
        run_id,
        workflow_id: row
            .try_get("workflow_id")
            .map_err(|e| map_sql_err("decode_run.wf", &e))?,
        plan_hash: opt_text("plan_hash")?,
        status,
        input,
        auth,
        output,
        error: opt_text("error_text")?,
        wakeup_step_key: opt_text("wakeup_step_key")?,
        wakeup_at_ms: int("wakeup_at_ms")?.map(from_i64),
        run_key: opt_text("run_key")?,
        parent_run_id: opt_text("parent_run_id")?,
        retry_of: match opt_text("retry_of")? {
            Some(run_id) => Some(RetryOf {
                run_id,
                by: opt_text("retried_by")?,
            }),
            None => None,
        },
        abandoned: decode_abandon(row)?,
        cancel: crate::cancel::decode(row)?,
        waited_ms: count("waited_ms")?,
        created_at_ms: count("created_at_ms")?,
        updated_at_ms: count("updated_at_ms")?,
        // Its tags are read by the ones that show them.
        facts: RunFacts {
            started_by: opt_text("started_by")?,
            subject: opt_text("subject")?,
            ..RunFacts::default()
        },
        lease: decode_lease(row)?,
    })
}

fn decode_abandon(row: &AnyRow) -> Result<Option<RunAbandon>, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("decode_run.abandon", &e);
    let reason: Option<String> = row.try_get("abandon_reason").map_err(err)?;
    let at: Option<i64> = row.try_get("abandoned_at_ms").map_err(err)?;
    Ok(match (reason, at) {
        (Some(reason), Some(at)) => Some(RunAbandon {
            reason,
            by: row.try_get("abandoned_by").map_err(err)?,
            at_ms: from_i64(at),
        }),
        _ => None,
    })
}

fn decode_lease(row: &AnyRow) -> Result<RunLease, BlokError> {
    let int = |col: &str| -> Result<Option<i64>, BlokError> {
        row.try_get::<Option<i64>, _>(col)
            .map_err(|e| map_sql_err("decode_run.lease", &e))
    };
    Ok(RunLease {
        owner: row
            .try_get("owner")
            .map_err(|e| map_sql_err("decode_run.owner", &e))?,
        generation: int("generation")?.map_or(0, from_i64),
        attempt: int("attempt")?.map_or(0, from_i64),
        lease_until_ms: int("lease_until_ms")?.map(from_i64),
        next_at_ms: int("next_at_ms")?.map(from_i64),
    })
}

const RUN_COLUMNS: &str = "run_id, workflow_id, status, input_json, auth_json, output_json, \
    error_text, wakeup_step_key, wakeup_at_ms, created_at_ms, updated_at_ms, plan_hash, owner, \
    generation, attempt, lease_until_ms, next_at_ms, run_key, parent_run_id, abandon_reason, \
    abandoned_by, abandoned_at_ms, cancel_reason, cancelled_by, cancel_at_ms, cancel_undo, \
    retry_of, retried_by, waited_ms, started_by, subject";

/// How a run ended, as `complete_run` records it.
pub(crate) struct RunEnd<'a> {
    status: RunStatus,
    /// As its column stores it.
    output: Option<String>,
    error: Option<&'a str>,
    updated_at_ms: u64,
}

/// Records the run's end. One that is not `completed` takes its failures along (`FAILED_FOR_GOOD`).
async fn finish_run(
    conn: &mut AnyConnection,
    fence: &Fence,
    end: &RunEnd<'_>,
    postgres: bool,
) -> Result<(), BlokError> {
    let update = format!(
        "UPDATE blok_runs SET {} WHERE run_id = $5 AND generation = $6",
        end_columns(1)
    );
    if end.status == RunStatus::Completed {
        return write_end(conn, fence, end, update).await;
    }
    if postgres {
        let forget = forget_failures("$5", "$6");
        let both = format!("WITH failed AS ({forget}) {update}");
        return write_end(conn, fence, end, both).await;
    }
    let fail = |e: sqlx::Error| map_sql_err("complete_run", &e);
    let mut tx = begin_write(conn, false).await.map_err(fail)?;
    sqlx::query(AssertSqlSafe(forget_failures("$1", "$2")))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    write_end(&mut tx, fence, end, update).await?;
    tx.commit().await.map_err(fail)
}

/// Whoever starts a failed run again has its failed steps tried again.
fn forget_failures(run: &str, generation: &str) -> String {
    format!(
        "DELETE FROM blok_run_steps WHERE run_id = {run} AND step_key LIKE '%{FAILED_FOR_GOOD}'
         AND EXISTS (SELECT 1 FROM blok_runs WHERE run_id = {run} AND generation = {generation})"
    )
}

async fn write_end(
    conn: &mut AnyConnection,
    fence: &Fence,
    end: &RunEnd<'_>,
    sql: String,
) -> Result<(), BlokError> {
    let done = sqlx::query(AssertSqlSafe(sql))
        .bind(end.status.as_str())
        .bind(end.output.as_deref())
        .bind(end.error)
        .bind(to_i64(end.updated_at_ms))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("complete_run", &e))?;
    fenced(done.rows_affected(), fence)
}

/// What a run's end writes, from four parameters starting at `$first`; the lease goes with it.
fn end_columns(first: usize) -> String {
    format!(
        "status = ${first}, output_json = ${}, error_text = ${}, wakeup_step_key = NULL, \
         wakeup_at_ms = NULL, updated_at_ms = ${}, owner = NULL, lease_until_ms = NULL",
        first + 1,
        first + 2,
        first + 3
    )
}

/// Rows per statement: two parameters each stays far below Postgres' 65535.
const STEP_ROWS: usize = 1000;

/// Each key's first output as JSON, oldest first: first write wins inside a batch too, since
/// two executions of a run may hand in the same step.
pub(crate) fn step_rows<'a>(
    seal: Option<&JournalSeal>,
    run_id: &str,
    steps: &'a [(String, Value)],
) -> Result<Vec<(&'a str, String)>, BlokError> {
    let mut seen = HashSet::new();
    steps
        .iter()
        .filter(|(key, _)| seen.insert(key.as_str()))
        .map(|(key, output)| {
            let json = sealed_json(seal, &Place::of_step(run_id, key), output)?;
            Ok((key.as_str(), json))
        })
        .collect()
}

/// One statement for the rows, first write wins, only while `fence` holds the run: `$1` is the
/// run, `$2` the generation, `$3` the time, then key and output per row. With `end` (Postgres
/// only) the same statement also records the run's end. `lock_run`: see `FENCE_LOCK`.
pub(crate) async fn insert_steps(
    conn: &mut AnyConnection,
    fence: &Fence,
    rows: &[(&str, String)],
    end: Option<&RunEnd<'_>>,
    lock_run: bool,
) -> Result<(), BlokError> {
    let values: Vec<String> = (1..=rows.len())
        .map(|i| format!("(${}, ${})", 2 * i + 2, 2 * i + 3))
        .collect();
    let insert = format!(
        "INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
         SELECT $1, column1, column2, $2, $3 FROM (VALUES {}) AS v
         WHERE EXISTS (SELECT 1 FROM blok_runs WHERE run_id = $1 AND generation = $2{})
         ON CONFLICT (run_id, step_key) DO NOTHING",
        values.join(", "),
        fence_lock(lock_run)
    );
    let p = 2 * rows.len() + 4;
    let sql = match end {
        None => insert,
        Some(end) => {
            let forget = match end.status {
                RunStatus::Completed => String::new(),
                _ => format!(", failed AS ({})", forget_failures("$1", "$2")),
            };
            format!(
                "WITH steps AS ({insert}){forget}
                 UPDATE blok_runs SET {} WHERE run_id = $1 AND generation = $2",
                end_columns(p)
            )
        }
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut query = sqlx::query(AssertSqlSafe(sql))
        .bind(&fence.run_id)
        .bind(to_i64(fence.generation))
        .bind(now_ms);
    for (key, output_json) in rows {
        query = query.bind(*key).bind(output_json.as_str());
    }
    if let Some(end) = end {
        query = query
            .bind(end.status.as_str())
            .bind(end.output.as_deref())
            .bind(end.error)
            .bind(to_i64(end.updated_at_ms));
    }
    let done = query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("save_steps", &e))?;
    match end {
        Some(_) => fenced(done.rows_affected(), fence),
        None if done.rows_affected() < u64::try_from(rows.len()).unwrap_or(u64::MAX) => {
            check_fence(conn, fence).await
        }
        None => Ok(()),
    }
}

/// Records an undo (its payload as [`undo_json`] gives it) once per step key, fenced; inside a transaction block's transaction (ADR 0027)
/// its own transaction is a savepoint.
pub(crate) async fn insert_undo(
    conn: &mut AnyConnection,
    is_postgres: bool,
    fence: &Fence,
    (step_key, payload_json): (&str, String),
) -> Result<(), BlokError> {
    let run_id = fence.run_id.as_str();
    let mut tx = begin_write(conn, is_postgres)
        .await
        .map_err(|e| map_sql_err("record_undo.begin", &e))?;
    if is_postgres {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), 101)")
            .bind(run_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_sql_err("record_undo.lock", &e))?;
    }
    check_fence(&mut tx, fence).await?;
    let exists =
        sqlx::query("SELECT seq FROM blok_run_undos WHERE run_id = $1 AND step_key = $2 LIMIT 1")
            .bind(run_id)
            .bind(step_key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| map_sql_err("record_undo.exists", &e))?;
    if exists.is_some() {
        return Ok(());
    }
    let max_row = sqlx::query(
        "SELECT COALESCE(MAX(seq), 0) AS max_seq FROM blok_run_undos WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| map_sql_err("record_undo.max_seq", &e))?;
    let next_seq: i64 = max_row
        .try_get::<i64, _>("max_seq")
        .map_err(|e| map_sql_err("record_undo.seq", &e))?
        + 1;
    sqlx::query(
        "INSERT INTO blok_run_undos (run_id, seq, step_key, payload_json)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(run_id)
    .bind(next_seq)
    .bind(step_key)
    .bind(payload_json)
    .execute(&mut *tx)
    .await
    .map_err(|e| map_sql_err("record_undo.insert", &e))?;
    tx.commit()
        .await
        .map_err(|e| map_sql_err("record_undo.commit", &e))?;
    Ok(())
}

/// Appends `event` while its generation still holds the run. `lock_run`: see `FENCE_LOCK`. With
/// `stoppable`, a step does not start in a run asked to stop; a transaction block writes its
/// events once its steps ran, so it takes them all.
pub(crate) async fn insert_event(
    conn: &mut AnyConnection,
    event: &RunEvent,
    lock_run: bool,
    stoppable: bool,
) -> Result<(), BlokError> {
    let starts = stoppable && event.kind == RunEventKind::Started;
    let open = if starts { GOES_ON } else { "" };
    let sql = format!(
        "INSERT INTO blok_run_events (run_id, generation, step_key, kind, at_ms, detail)
         SELECT $1, $2, $3, $4, $5, $6
         WHERE EXISTS (SELECT 1 FROM blok_runs WHERE run_id = $1 AND generation = $2{open}{})
         ON CONFLICT (run_id, generation, step_key, kind) DO NOTHING",
        fence_lock(lock_run)
    );
    let done = sqlx::query(AssertSqlSafe(sql))
        .bind(&event.run_id)
        .bind(to_i64(event.generation))
        .bind(&event.step_key)
        .bind(event.kind.as_str())
        .bind(to_i64(event.at_ms))
        .bind(event.detail.as_deref())
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("append_event", &e))?;
    if done.rows_affected() == 0 {
        check_fence(conn, &event_fence(event)).await?;
        if starts {
            return refuse_stopping(conn, &event.run_id).await;
        }
    }
    Ok(())
}

/// Leaves out a run asked to stop, unless it already undoes (`cancel::STOPPING`).
const GOES_ON: &str = " AND (cancel_at_ms IS NULL OR status <> 'running')";

/// A `started` event that wrote nothing: it was there already, or the run was asked to stop.
async fn refuse_stopping(conn: &mut AnyConnection, run_id: &str) -> Result<(), BlokError> {
    if crate::cancel::stopping(conn, run_id).await? {
        return Err(BlokError::run_cancelled(run_id));
    }
    Ok(())
}

/// The signal `name` of a `blok_run_signals` row, opened.
fn signal_of(
    row: &AnyRow,
    seal: Option<&JournalSeal>,
    run_id: &str,
    name: &str,
) -> Result<Signal, BlokError> {
    let payload: String = row
        .try_get("payload_json")
        .map_err(|e| map_sql_err("signal.payload", &e))?;
    let payload = opened(seal, &signal_place(run_id, name), payload)?;
    let at_ms: i64 = row
        .try_get("at_ms")
        .map_err(|e| map_sql_err("signal.at", &e))?;
    Ok(Signal {
        payload: serde_json::from_str(&payload).map_err(|e| map_json_err("signal.payload", &e))?,
        at_ms: from_i64(at_ms),
    })
}

fn event_fence(event: &RunEvent) -> Fence {
    Fence {
        run_id: event.run_id.clone(),
        generation: event.generation,
    }
}

/// Postgres: `rows` and a step's `started` event in one statement, while the event's generation
/// holds the run (its row share-locked, see `FENCE_LOCK`). `flush` is `SqlStore::no_flush` or NULL.
async fn insert_start(
    conn: &mut AnyConnection,
    event: &RunEvent,
    rows: &[(&str, String)],
    flush: &str,
) -> Result<(), BlokError> {
    let steps = if rows.is_empty() {
        String::new()
    } else {
        let values: Vec<String> = (0..rows.len())
            .map(|i| format!("(${}, ${})", 2 * i + 6, 2 * i + 7))
            .collect();
        format!(
            ", steps AS (
                 INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
                 SELECT $1, column1, column2, $2, $5 FROM held, (VALUES {}) AS v
                 ON CONFLICT (run_id, step_key) DO NOTHING)",
            values.join(", ")
        )
    };
    let sql = format!(
        "WITH held AS (
             SELECT run_id FROM blok_runs WHERE run_id = $1 AND generation = $2{GOES_ON}{FENCE_LOCK}){steps}
         INSERT INTO blok_run_events (run_id, generation, step_key, kind, at_ms, detail)
         SELECT $1, $2, $3, $4, $5, NULL FROM held
         ON CONFLICT (run_id, generation, step_key, kind) DO NOTHING
         RETURNING {flush}"
    );
    let mut query = sqlx::query(AssertSqlSafe(sql))
        .bind(&event.run_id)
        .bind(to_i64(event.generation))
        .bind(&event.step_key)
        .bind(event.kind.as_str())
        .bind(to_i64(event.at_ms));
    for (key, output_json) in rows {
        query = query.bind(*key).bind(output_json.as_str());
    }
    let written = query
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| map_sql_err("start_step", &e))?;
    if written.is_some() {
        return Ok(());
    }
    // The event was there already, another generation holds the run, or it was stopped.
    check_fence(conn, &event_fence(event)).await?;
    refuse_stopping(conn, &event.run_id).await
}

/// On Postgres, a fenced write takes a share lock on the run's row (`FENCE_LOCK`). Under READ
/// COMMITTED its `EXISTS` otherwise reads a snapshot and locks nothing, so a claim can commit
/// between the check and the insert: the old holder's `started` event lands after the new holder
/// counted the starts, and both send the step's effect with `ctx.stepStarts` 1 (BLOK-101, found
/// by `verify/tla/DurableRuns.tla`, config `postgres`). With the lock, a claim waits for the
/// insert, or the insert waits for the claim and then finds the generation moved on. SQLite runs
/// one writer at a time and needs none. Writes inside a transaction block's transaction take
/// none either: they would hold the lock until the block commits and stall the lease renewal,
/// and the block's own marker already fences them.
const FENCE_LOCK: &str = " FOR SHARE";

fn fence_lock(lock_run: bool) -> &'static str {
    if lock_run { FENCE_LOCK } else { "" }
}

/// Inside a transaction block's transaction (ADR 0027), the row that says the block committed, or
/// a lone step's own output. A fence that moved on, or a row an earlier holder's commit already
/// wrote under this key, answers `lease_lost`: the caller rolls back and the run replays.
pub(crate) async fn insert_block_marker(
    conn: &mut AnyConnection,
    seal: Option<&JournalSeal>,
    fence: &Fence,
    (marker, value): &(String, Value),
) -> Result<(), BlokError> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let value = sealed_json(seal, &Place::of_step(&fence.run_id, marker), value)?;
    let done = sqlx::query(
        "INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
         SELECT $1, $3, $5, $2, $4
         WHERE EXISTS (SELECT 1 FROM blok_runs WHERE run_id = $1 AND generation = $2)
         ON CONFLICT (run_id, step_key) DO NOTHING",
    )
    .bind(&fence.run_id)
    .bind(to_i64(fence.generation))
    .bind(marker)
    .bind(now_ms)
    .bind(value)
    .execute(&mut *conn)
    .await
    .map_err(|e| map_sql_err("commit_block", &e))?;
    fenced(done.rows_affected(), fence)
}
