//! Port 1/6: `RunJournal` implementation over `SqlStore` (SQLite + PostgreSQL).

use std::collections::HashSet;

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::{RunJournal, RunLease, RunRecord, RunStatus, UndoEntry, jitter_permille};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Connection, Row};

use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64};

#[async_trait]
impl RunJournal for SqlStore {
    async fn start_run(&self, record: &RunRecord) -> Result<(), BlokError> {
        let input_json =
            serde_json::to_string(&record.input).map_err(|e| map_json_err("start_run", &e))?;
        let auth_json = record
            .auth
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| map_json_err("start_run.auth", &e))?;
        let output_json = record
            .output
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| map_json_err("start_run.output", &e))?;

        // A resumed run takes the lease unless a live holder has it (the claim that resumed it).
        let free = "(blok_runs.lease_until_ms IS NULL OR blok_runs.lease_until_ms <= EXCLUDED.updated_at_ms)";
        let sql = "INSERT INTO blok_runs
                (run_id, workflow_id, status, input_json, auth_json, output_json, error_text,
                 wakeup_step_key, wakeup_at_ms, created_at_ms, updated_at_ms, plan_hash,
                 owner, generation, attempt, lease_until_ms, next_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
             ON CONFLICT (run_id) DO UPDATE SET
                plan_hash = COALESCE(blok_runs.plan_hash, EXCLUDED.plan_hash),
                status = 'running',
                wakeup_step_key = NULL,
                wakeup_at_ms = NULL,
                updated_at_ms = EXCLUDED.updated_at_ms,
                owner = CASE WHEN {FREE} THEN EXCLUDED.owner ELSE blok_runs.owner END,
                generation = CASE WHEN {FREE} THEN blok_runs.generation + 1
                    ELSE blok_runs.generation END,
                attempt = CASE WHEN {FREE} THEN blok_runs.attempt + 1 ELSE blok_runs.attempt END,
                lease_until_ms = CASE WHEN {FREE} THEN EXCLUDED.lease_until_ms
                    ELSE blok_runs.lease_until_ms END,
                next_at_ms = CASE WHEN {FREE} THEN EXCLUDED.next_at_ms ELSE blok_runs.next_at_ms END"
            .replace("{FREE}", free);
        let lease = &record.lease;
        sqlx::query(&sql)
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
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("start_run", &e))?;
        Ok(())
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
             ON CONFLICT (plan_hash) DO NOTHING",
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
        let row = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM blok_runs WHERE run_id = $1"
        ))
        .bind(run_id)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("get_run", &e))?;
        row.as_ref().map(decode_run_row).transpose()
    }

    async fn complete_run(
        &self,
        run_id: &str,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let end = RunEnd {
            status,
            output,
            error,
            updated_at_ms,
        };
        finish_run(&mut *self.conn().await?, run_id, &end).await
    }

    async fn complete_run_with_steps(
        &self,
        run_id: &str,
        steps: &[(String, Value)],
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let end = RunEnd {
            status,
            output,
            error,
            updated_at_ms,
        };
        let rows = step_rows(steps)?;
        let mut conn = self.conn().await?;
        // Postgres: the last steps and the run's end in one statement, one round trip.
        if self.is_postgres && !rows.is_empty() && rows.len() <= STEP_ROWS {
            return upsert_steps(&mut conn, run_id, &rows, Some(&end)).await;
        }
        for chunk in rows.chunks(STEP_ROWS) {
            upsert_steps(&mut conn, run_id, chunk, None).await?;
        }
        finish_run(&mut conn, run_id, &end).await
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
                let val = serde_json::from_str(&raw).map_err(|e| map_json_err("get_step", &e))?;
                Ok(Some(val))
            }
        }
    }

    async fn save_step(
        &self,
        run_id: &str,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        let output_json =
            serde_json::to_string(output).map_err(|e| map_json_err("save_step", &e))?;
        let rows = [(step_key, output_json)];
        upsert_steps(&mut *self.conn().await?, run_id, &rows, None).await
    }

    async fn save_steps(&self, run_id: &str, steps: &[(String, Value)]) -> Result<(), BlokError> {
        let rows = step_rows(steps)?;
        let mut conn = self.conn().await?;
        // No transaction: rows go oldest first, so a step with effects is never stored before
        // the inputs it used, and a crash between statements only leaves results to reuse.
        for chunk in rows.chunks(STEP_ROWS) {
            upsert_steps(&mut conn, run_id, chunk, None).await?;
        }
        Ok(())
    }

    async fn record_undo(
        &self,
        run_id: &str,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError> {
        let payload_json =
            serde_json::to_string(payload).map_err(|e| map_json_err("record_undo", &e))?;
        let mut conn = self.conn().await?;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| map_sql_err("record_undo.begin", &e))?;
        if self.is_postgres {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), 101)")
                .bind(run_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| map_sql_err("record_undo.lock", &e))?;
        }
        let exists = sqlx::query(
            "SELECT seq FROM blok_run_undos WHERE run_id = $1 AND step_key = $2 LIMIT 1",
        )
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
        run_id: &str,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        sqlx::query(
            "UPDATE blok_runs
             SET status = 'waiting', wakeup_step_key = $1, wakeup_at_ms = $2, updated_at_ms = $3,
                 next_at_ms = $2, owner = NULL, lease_until_ms = NULL, attempt = 0
             WHERE run_id = $4",
        )
        .bind(step_key)
        .bind(wakeup_at_ms.map(to_i64))
        .bind(to_i64(updated_at_ms))
        .bind(run_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("schedule_wakeup", &e))?;
        Ok(())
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
        let lock = if self.is_postgres {
            "FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE blok_runs SET
                owner = $1, lease_until_ms = $3, generation = generation + 1,
                attempt = attempt + 1, status = 'running', updated_at_ms = $2,
                next_at_ms = $2 + (CASE WHEN attempt >= 9 THEN 600000
                    ELSE CAST(1000 AS BIGINT) << CAST(attempt + 1 AS INTEGER) END) * $4 / 1000
             WHERE run_id IN (
                SELECT run_id FROM blok_runs
                WHERE status IN ('running', 'waiting') AND next_at_ms <= $2
                  AND (lease_until_ms IS NULL OR lease_until_ms <= $2)
                ORDER BY next_at_ms, run_id LIMIT $5 {lock})
             RETURNING {RUN_COLUMNS}"
        );
        let rows = sqlx::query(&sql)
            .bind(worker)
            .bind(to_i64(now_ms))
            .bind(to_i64(now_ms.saturating_add(lease_ms)))
            .bind(to_i64(jitter_permille()))
            .bind(i64::from(limit))
            .fetch_all(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("claim_runs", &e))?;
        rows.iter().map(decode_run_row).collect()
    }

    async fn renew_lease(
        &self,
        run_id: &str,
        owner: &str,
        until_ms: u64,
    ) -> Result<bool, BlokError> {
        let done = sqlx::query(
            "UPDATE blok_runs SET lease_until_ms = $1
             WHERE run_id = $2 AND owner = $3 AND status = 'running'",
        )
        .bind(to_i64(until_ms))
        .bind(run_id)
        .bind(owner)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("renew_lease", &e))?;
        Ok(done.rows_affected() > 0)
    }
}

fn decode_run_row(row: &AnyRow) -> Result<RunRecord, BlokError> {
    let status_raw: String = row
        .try_get("status")
        .map_err(|e| map_sql_err("decode_run.status", &e))?;
    let status = RunStatus::parse_str(&status_raw).ok_or_else(|| {
        BlokError::unexpected(format!("Unknown run status \"{status_raw}\"."), "store.sql")
    })?;
    let input_raw: String = row
        .try_get("input_json")
        .map_err(|e| map_sql_err("decode_run.input", &e))?;
    let input =
        serde_json::from_str(&input_raw).map_err(|e| map_json_err("decode_run.input", &e))?;
    let auth_raw: Option<String> = row
        .try_get("auth_json")
        .map_err(|e| map_sql_err("decode_run.auth", &e))?;
    let auth = auth_raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| map_json_err("decode_run.auth", &e))?;
    let output_raw: Option<String> = row
        .try_get("output_json")
        .map_err(|e| map_sql_err("decode_run.output", &e))?;
    let output = output_raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| map_json_err("decode_run.output", &e))?;
    Ok(RunRecord {
        run_id: row
            .try_get("run_id")
            .map_err(|e| map_sql_err("decode_run.id", &e))?,
        workflow_id: row
            .try_get("workflow_id")
            .map_err(|e| map_sql_err("decode_run.wf", &e))?,
        plan_hash: row
            .try_get("plan_hash")
            .map_err(|e| map_sql_err("decode_run.plan", &e))?,
        status,
        input,
        auth,
        output,
        error: row
            .try_get("error_text")
            .map_err(|e| map_sql_err("decode_run.err", &e))?,
        wakeup_step_key: row
            .try_get("wakeup_step_key")
            .map_err(|e| map_sql_err("decode_run.wake_key", &e))?,
        wakeup_at_ms: row
            .try_get::<Option<i64>, _>("wakeup_at_ms")
            .map_err(|e| map_sql_err("decode_run.wake_at", &e))?
            .map(from_i64),
        created_at_ms: from_i64(
            row.try_get("created_at_ms")
                .map_err(|e| map_sql_err("decode_run.created", &e))?,
        ),
        updated_at_ms: from_i64(
            row.try_get("updated_at_ms")
                .map_err(|e| map_sql_err("decode_run.updated", &e))?,
        ),
        lease: decode_lease(row)?,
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
    generation, attempt, lease_until_ms, next_at_ms";

/// How a run ended, as `complete_run` records it.
struct RunEnd<'a> {
    status: RunStatus,
    output: Option<&'a Value>,
    error: Option<&'a str>,
    updated_at_ms: u64,
}

async fn finish_run(
    conn: &mut AnyConnection,
    run_id: &str,
    end: &RunEnd<'_>,
) -> Result<(), BlokError> {
    let output_json = end
        .output
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| map_json_err("complete_run", &e))?;
    sqlx::query(
        "UPDATE blok_runs
         SET status = $1, output_json = $2, error_text = $3,
             wakeup_step_key = NULL, wakeup_at_ms = NULL, updated_at_ms = $4
         WHERE run_id = $5",
    )
    .bind(end.status.as_str())
    .bind(output_json)
    .bind(end.error)
    .bind(to_i64(end.updated_at_ms))
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(|e| map_sql_err("complete_run", &e))?;
    Ok(())
}

/// Rows per statement: two parameters each stays far below Postgres' 65535.
const STEP_ROWS: usize = 1000;

/// Each key's last output as JSON, in the order of those last writes: Postgres refuses one
/// statement that updates a row twice, and two executions of a run may hand in the same step.
fn step_rows(steps: &[(String, Value)]) -> Result<Vec<(&str, String)>, BlokError> {
    let mut seen = HashSet::new();
    let mut rows = steps
        .iter()
        .rev()
        .filter(|(key, _)| seen.insert(key.as_str()))
        .map(|(key, output)| {
            let json = serde_json::to_string(output).map_err(|e| map_json_err("save_step", &e))?;
            Ok((key.as_str(), json))
        })
        .collect::<Result<Vec<_>, BlokError>>()?;
    rows.reverse();
    Ok(rows)
}

/// One statement for the rows (`$1` is the run, then key and output per row); with `end`
/// (Postgres only) the same statement also records the run's end.
async fn upsert_steps(
    conn: &mut AnyConnection,
    run_id: &str,
    rows: &[(&str, String)],
    end: Option<&RunEnd<'_>>,
) -> Result<(), BlokError> {
    let values: Vec<String> = (1..=rows.len())
        .map(|i| format!("($1, ${}, ${})", 2 * i, 2 * i + 1))
        .collect();
    let insert = format!(
        "INSERT INTO blok_run_steps (run_id, step_key, output_json) VALUES {}
         ON CONFLICT (run_id, step_key) DO UPDATE SET output_json = EXCLUDED.output_json",
        values.join(", ")
    );
    let p = 2 * rows.len() + 2;
    let sql = match end {
        None => insert,
        Some(_) => format!(
            "WITH steps AS ({insert})
             UPDATE blok_runs SET status = ${p}, output_json = ${}, error_text = ${},
                 wakeup_step_key = NULL, wakeup_at_ms = NULL, updated_at_ms = ${}
             WHERE run_id = $1",
            p + 1,
            p + 2,
            p + 3
        ),
    };
    let mut query = sqlx::query(&sql).bind(run_id);
    for (key, output_json) in rows {
        query = query.bind(*key).bind(output_json.as_str());
    }
    if let Some(end) = end {
        let output_json = end
            .output
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| map_json_err("complete_run", &e))?;
        query = query
            .bind(end.status.as_str())
            .bind(output_json)
            .bind(end.error)
            .bind(to_i64(end.updated_at_ms));
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("save_steps", &e))?;
    Ok(())
}
