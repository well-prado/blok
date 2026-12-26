//! Failures the workflows with a `runs` trigger hear about (`blok_run_failures`, ADR 0075).

use std::collections::BTreeMap;

use blok_domain::{BlokError, FailureKind};
use blok_engine::{FailureEnd, NotedFailure, RunFailure, RunStatus};
use sqlx::any::AnyRow;
use sqlx::{AssertSqlSafe, Row};

use crate::store::{SqlStore, from_i64, map_sql_err, to_i64};

const COLUMNS: &str =
    "run_id, kind, workflow_id, step, node, code, message, attempt, started_at_ms, at_ms";

impl SqlStore {
    pub(crate) async fn keep_failure(&self, failure: &RunFailure) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_run_failures (run_id, kind, workflow_id, step, node, code, message,
                 attempt, started_at_ms, at_ms, due_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
             ON CONFLICT (run_id, kind) DO UPDATE SET
                 workflow_id = excluded.workflow_id, step = excluded.step, node = excluded.node,
                 code = excluded.code, message = excluded.message, attempt = excluded.attempt,
                 started_at_ms = excluded.started_at_ms, at_ms = excluded.at_ms,
                 due_at_ms = excluded.due_at_ms, told_at_ms = NULL
             WHERE blok_run_failures.told_at_ms IS NOT NULL",
        )
        .bind(&failure.run_id)
        .bind(failure.kind.as_str())
        .bind(&failure.workflow_id)
        .bind(&failure.step)
        .bind(&failure.node)
        .bind(&failure.code)
        // Postgres takes no NUL in a text.
        .bind(failure.message.replace('\0', ""))
        .bind(to_i64(failure.attempt))
        .bind(to_i64(failure.started_at_ms))
        .bind(to_i64(failure.at_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("note_failure", &e))?;
        Ok(())
    }

    pub(crate) async fn lease_failures(
        &self,
        (now_ms, until_ms): (u64, u64),
        limit: u32,
    ) -> Result<Vec<NotedFailure>, BlokError> {
        let err = |e: sqlx::Error| map_sql_err("take_failures", &e);
        let lock = if self.is_postgres {
            "FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE blok_run_failures SET due_at_ms = $2 WHERE (run_id, kind) IN (
                SELECT run_id, kind FROM blok_run_failures
                WHERE told_at_ms IS NULL AND due_at_ms <= $1
                ORDER BY due_at_ms, at_ms LIMIT $3 {lock})
             RETURNING {COLUMNS}"
        );
        let mut conn = self.conn().await?;
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(to_i64(now_ms))
            .bind(to_i64(until_ms))
            .bind(i64::from(limit))
            .fetch_all(&mut *conn)
            .await
            .map_err(err)?;
        let mut failures: Vec<RunFailure> = rows.iter().map(decode).collect::<Result<_, _>>()?;
        failures.sort_by_key(|failure| (failure.at_ms, failure.key()));
        let mut told = BTreeMap::new();
        let mut noted = Vec::with_capacity(failures.len());
        for failure in failures {
            let group = failure.group();
            if !told.contains_key(&group) {
                let last: Option<i64> = sqlx::query_scalar(
                    "SELECT MAX(told_at_ms) FROM blok_run_failures
                     WHERE workflow_id = $1 AND kind = $2 AND code = $3 AND node = $4",
                )
                .bind(&failure.workflow_id)
                .bind(failure.kind.as_str())
                .bind(&failure.code)
                .bind(&failure.node)
                .fetch_one(&mut *conn)
                .await
                .map_err(err)?;
                told.insert(group.clone(), last.map(from_i64));
            }
            let status: Option<String> =
                sqlx::query_scalar("SELECT status FROM blok_runs WHERE run_id = $1")
                    .bind(&failure.run_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(err)?;
            noted.push(NotedFailure {
                run_status: status.as_deref().and_then(RunStatus::parse_str),
                last_told_ms: told.get(&group).copied().flatten(),
                failure,
            });
        }
        Ok(noted)
    }

    pub(crate) async fn end_failures(
        &self,
        failures: &[(String, FailureKind)],
        end: FailureEnd,
    ) -> Result<(), BlokError> {
        let (sql, at) = match end {
            FailureEnd::Told(at) => (
                "UPDATE blok_run_failures SET told_at_ms = $3 WHERE run_id = $1 AND kind = $2",
                at,
            ),
            FailureEnd::Later(at) => (
                "UPDATE blok_run_failures SET due_at_ms = $3 WHERE run_id = $1 AND kind = $2",
                at,
            ),
            FailureEnd::Dropped => (
                "DELETE FROM blok_run_failures WHERE run_id = $1 AND kind = $2 AND at_ms <= $3",
                u64::MAX,
            ),
        };
        let mut conn = self.conn().await?;
        for (run_id, kind) in failures {
            sqlx::query(sql)
                .bind(run_id)
                .bind(kind.as_str())
                .bind(to_i64(at))
                .execute(&mut *conn)
                .await
                .map_err(|e| map_sql_err("settle_failures", &e))?;
        }
        Ok(())
    }
}

fn decode(row: &AnyRow) -> Result<RunFailure, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("take_failures", &e);
    let text = |name: &str| row.try_get::<String, _>(name).map_err(err);
    let number = |name: &str| row.try_get::<i64, _>(name).map(from_i64).map_err(err);
    let kind = text("kind")?;
    let kind = FailureKind::parse(&kind).ok_or_else(|| {
        BlokError::unexpected(format!("Unknown failure kind \"{kind}\"."), "store.sql")
    })?;
    Ok(RunFailure {
        run_id: text("run_id")?,
        kind,
        workflow_id: text("workflow_id")?,
        step: text("step")?,
        node: text("node")?,
        code: text("code")?,
        message: text("message")?,
        attempt: number("attempt")?,
        started_at_ms: number("started_at_ms")?,
        at_ms: number("at_ms")?,
    })
}
