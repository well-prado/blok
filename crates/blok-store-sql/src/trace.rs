//! Port 5/6: `TraceStore` implementation over `SqlStore` (runs & spans for Studio / Blok Cloud).

use async_trait::async_trait;
use blok_domain::{BlokError, Span};
use blok_engine::{TraceQuery, TraceRun, TraceSpan, TraceStore};
use sqlx::Row;

use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64};

#[async_trait]
impl TraceStore for SqlStore {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_trace_runs
                (run_id, workflow_id, ok, error_code, duration_ms, started_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (run_id) DO UPDATE SET
                ok = EXCLUDED.ok,
                error_code = EXCLUDED.error_code,
                duration_ms = EXCLUDED.duration_ms",
        )
        .bind(&run.run_id)
        .bind(&run.workflow_id)
        .bind(i64::from(run.ok))
        .bind(run.error_code.as_deref())
        .bind(run.duration_ms)
        .bind(to_i64(run.started_at_ms))
        .execute(&self.pool)
        .await
        .map_err(|e| map_sql_err("trace.save_run", &e))?;
        Ok(())
    }

    async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError> {
        let span_json =
            serde_json::to_string(&span.span).map_err(|e| map_json_err("trace.save_span", &e))?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| map_sql_err("trace.save_span.begin", &e))?;
        if self.is_postgres {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), 102)")
                .bind(&span.run_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| map_sql_err("trace.save_span.lock", &e))?;
        }
        let max_row = sqlx::query(
            "SELECT COALESCE(MAX(seq), 0) AS max_seq FROM blok_trace_spans WHERE run_id = $1",
        )
        .bind(&span.run_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| map_sql_err("trace.save_span.max_seq", &e))?;
        let next_seq: i64 = max_row
            .try_get::<i64, _>("max_seq")
            .map_err(|e| map_sql_err("trace.save_span.seq", &e))?
            + 1;
        sqlx::query(
            "INSERT INTO blok_trace_spans (run_id, seq, span_json, recorded_at_ms)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&span.run_id)
        .bind(next_seq)
        .bind(span_json)
        .bind(to_i64(span.recorded_at_ms))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("trace.save_span.insert", &e))?;
        tx.commit()
            .await
            .map_err(|e| map_sql_err("trace.save_span.commit", &e))?;
        Ok(())
    }

    async fn query_runs(&self, query: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
        let has_wf = i64::from(query.workflow_id.is_some());
        let wf_val = query.workflow_id.as_deref().unwrap_or("");
        let has_ok = i64::from(query.ok.is_some());
        let ok_val = i64::from(query.ok.unwrap_or(false));
        let limit = if query.limit > 0 {
            i64::from(query.limit)
        } else {
            10_000
        };

        let rows = sqlx::query(
            "SELECT run_id, workflow_id, ok, error_code, duration_ms, started_at_ms
             FROM blok_trace_runs
             WHERE ($1 = 0 OR workflow_id = $2)
               AND ($3 = 0 OR ok = $4)
             ORDER BY started_at_ms DESC, run_id ASC
             LIMIT $5",
        )
        .bind(has_wf)
        .bind(wf_val)
        .bind(has_ok)
        .bind(ok_val)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sql_err("trace.query_runs", &e))?;

        rows.iter()
            .map(|r| {
                let ok_int: i64 = r
                    .try_get("ok")
                    .map_err(|e| map_sql_err("trace.query_runs.ok", &e))?;
                Ok(TraceRun {
                    run_id: r
                        .try_get("run_id")
                        .map_err(|e| map_sql_err("trace.query_runs.id", &e))?,
                    workflow_id: r
                        .try_get("workflow_id")
                        .map_err(|e| map_sql_err("trace.query_runs.wf", &e))?,
                    ok: ok_int != 0,
                    error_code: r
                        .try_get("error_code")
                        .map_err(|e| map_sql_err("trace.query_runs.err", &e))?,
                    duration_ms: r
                        .try_get("duration_ms")
                        .map_err(|e| map_sql_err("trace.query_runs.dur", &e))?,
                    started_at_ms: from_i64(
                        r.try_get("started_at_ms")
                            .map_err(|e| map_sql_err("trace.query_runs.start", &e))?,
                    ),
                })
            })
            .collect()
    }

    async fn get_spans(&self, run_id: &str) -> Result<Vec<TraceSpan>, BlokError> {
        let rows = sqlx::query(
            "SELECT run_id, span_json, recorded_at_ms
             FROM blok_trace_spans WHERE run_id = $1 ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sql_err("trace.get_spans", &e))?;

        rows.iter()
            .map(|r| {
                let raw: String = r
                    .try_get("span_json")
                    .map_err(|e| map_sql_err("trace.get_spans.json", &e))?;
                let span: Span =
                    serde_json::from_str(&raw).map_err(|e| map_json_err("trace.get_spans", &e))?;
                Ok(TraceSpan {
                    run_id: r
                        .try_get("run_id")
                        .map_err(|e| map_sql_err("trace.get_spans.id", &e))?,
                    span,
                    recorded_at_ms: from_i64(
                        r.try_get("recorded_at_ms")
                            .map_err(|e| map_sql_err("trace.get_spans.ts", &e))?,
                    ),
                })
            })
            .collect()
    }
}
