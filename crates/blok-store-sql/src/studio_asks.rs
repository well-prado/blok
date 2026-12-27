//! What a Studio in a process of its own asks of the app, and which processes the app has
//! (BLOK-453).

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::WAKE_CHANNEL;
use blok_engine::studio_asks::{
    ASK_LEASE_MS, ASK_TRIES, AppHere, AskState, StudioAnswer, StudioAsk, StudioAsks,
};
use sqlx::Row;
use sqlx::any::AnyRow;

use crate::seal::{JournalSeal, Place, opened, sealed};
use crate::store::{SqlStore, from_i64, map_sql_err, to_i64};

/// A process that has workers takes what is for anybody; each takes what is for itself. The last
/// condition is read again once another process, which was first, has committed.
const TAKE: &str = "UPDATE blok_studio_asks
    SET taken_by = $1, lease_until_ms = $2, tries = tries + 1
    WHERE id = (
        SELECT id FROM blok_studio_asks
        WHERE answer IS NULL
          AND (for_app = $1 OR (for_app IS NULL AND $3 = 1))
          AND ((taken_by IS NULL AND until_ms > $4)
               OR (lease_until_ms <= $4 AND tries <= $5))
        ORDER BY at_ms, id LIMIT 1)
      AND answer IS NULL AND (taken_by IS NULL OR lease_until_ms <= $4)
    RETURNING id, at_ms, until_ms, who, method, uri, idempotency_key, body, again, for_app, tries";

/// Where the text of an ask is, for the key that seals the journal: a signal's payload and a
/// rerun's filled-in secrets are the app's data.
const fn asked(id: &str) -> Place<'_> {
    Place::of_run(id, "studio_ask")
}

const fn answered(id: &str) -> Place<'_> {
    Place::of_run(id, "studio_answer")
}

#[async_trait]
impl StudioAsks for SqlStore {
    async fn add_ask(&self, ask: &StudioAsk) -> Result<(), BlokError> {
        let body = sealed(self.seal.as_deref(), &asked(&ask.id), ask.body.clone())?;
        sqlx::query(
            "INSERT INTO blok_studio_asks
                (id, at_ms, until_ms, who, method, uri, idempotency_key, body, again, for_app, tries)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 0)",
        )
        .bind(&ask.id)
        .bind(to_i64(ask.at_ms))
        .bind(to_i64(ask.until_ms))
        .bind(&ask.who)
        .bind(&ask.method)
        .bind(ask.uri.replace('\0', ""))
        .bind(&ask.idempotency_key)
        .bind(body)
        .bind(i64::from(ask.again))
        .bind(&ask.for_app)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.add_ask", &e))?;
        if self.is_postgres {
            // Without it the app finds the ask at its next look.
            let told = sqlx::query("SELECT CAST(pg_notify($1, 'studio') AS TEXT)")
                .bind(WAKE_CHANNEL)
                .execute(&mut *self.conn().await?)
                .await;
            if let Err(err) = told {
                eprintln!("[blok-studio] the app was not woken for an action: {err}");
            }
        }
        Ok(())
    }

    async fn any_ask(&self) -> Result<bool, BlokError> {
        let any: Option<i64> =
            sqlx::query_scalar("SELECT CAST(1 AS BIGINT) FROM blok_studio_asks LIMIT 1")
                .fetch_optional(&mut *self.conn().await?)
                .await
                .map_err(|e| map_sql_err("studio.any_ask", &e))?;
        Ok(any.is_some())
    }

    async fn take_ask(&self, app: &AppHere, now_ms: u64) -> Result<Option<StudioAsk>, BlokError> {
        let row = sqlx::query(TAKE)
            .bind(&app.instance)
            .bind(to_i64(now_ms + ASK_LEASE_MS))
            .bind(i64::from(app.workers))
            .bind(to_i64(now_ms))
            .bind(i64::from(ASK_TRIES))
            .fetch_optional(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.take_ask", &e))?;
        row.map(|row| ask_of_row(&row, self.seal.as_deref()))
            .transpose()
    }

    async fn keep_ask(&self, id: &str, instance: &str, now_ms: u64) -> Result<bool, BlokError> {
        let kept = sqlx::query(
            "UPDATE blok_studio_asks SET lease_until_ms = $3 WHERE id = $1 AND taken_by = $2",
        )
        .bind(id)
        .bind(instance)
        .bind(to_i64(now_ms + ASK_LEASE_MS))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.keep_ask", &e))?;
        Ok(kept.rows_affected() > 0)
    }

    async fn answer_ask(
        &self,
        id: &str,
        instance: &str,
        answer: &StudioAnswer,
    ) -> Result<bool, BlokError> {
        let body = sealed(self.seal.as_deref(), &answered(id), answer.body.clone())?;
        // What was asked is no longer needed.
        let done = sqlx::query(
            "UPDATE blok_studio_asks
             SET status = $3, content_type = $4, answer = $5, body = '', lease_until_ms = NULL
             WHERE id = $1 AND taken_by = $2",
        )
        .bind(id)
        .bind(instance)
        .bind(i64::from(answer.status))
        .bind(&answer.content_type)
        .bind(body)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.answer_ask", &e))?;
        Ok(done.rows_affected() > 0)
    }

    async fn ask_state(&self, id: &str) -> Result<AskState, BlokError> {
        let row = sqlx::query(
            "SELECT taken_by, status, content_type, answer FROM blok_studio_asks WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.ask_state", &e))?;
        let Some(row) = row else {
            return Ok(AskState::Gone);
        };
        let err = |e: sqlx::Error| map_sql_err("studio.ask_row", &e);
        let text = |col: &str| row.try_get::<Option<String>, _>(col).map_err(err);
        let Some(body) = text("answer")? else {
            let taken = text("taken_by")?.is_some();
            return Ok(if taken {
                AskState::Taken
            } else {
                AskState::Waiting
            });
        };
        let status: Option<i64> = row.try_get("status").map_err(err)?;
        Ok(AskState::Answered(StudioAnswer {
            status: status.and_then(|s| u16::try_from(s).ok()).unwrap_or(500),
            content_type: text("content_type")?.unwrap_or_default(),
            body: opened(self.seal.as_deref(), &answered(id), body)?,
        }))
    }

    async fn take_back_ask(&self, id: &str) -> Result<bool, BlokError> {
        let sql = "DELETE FROM blok_studio_asks WHERE id = $1 AND taken_by IS NULL";
        let gone = sqlx::query(sql)
            .bind(id)
            .execute(&mut *self.conn().await?)
            .await;
        let gone = gone.map_err(|e| map_sql_err("studio.take_back_ask", &e))?;
        Ok(gone.rows_affected() > 0)
    }

    async fn forget_ask(&self, id: &str) -> Result<(), BlokError> {
        sqlx::query("DELETE FROM blok_studio_asks WHERE id = $1 AND answer IS NOT NULL")
            .bind(id)
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.forget_ask", &e))?;
        Ok(())
    }

    async fn drop_late_asks(&self, now_ms: u64) -> Result<Vec<String>, BlokError> {
        sqlx::query_scalar(
            "DELETE FROM blok_studio_asks WHERE taken_by IS NULL AND until_ms <= $1 RETURNING id",
        )
        .bind(to_i64(now_ms))
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.drop_late_asks", &e))
    }

    async fn app_is_here(&self, app: &AppHere) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_studio_apps (instance, workers, until_ms) VALUES ($1, $2, $3)
             ON CONFLICT (instance)
             DO UPDATE SET workers = excluded.workers, until_ms = excluded.until_ms",
        )
        .bind(&app.instance)
        .bind(i64::from(app.workers))
        .bind(to_i64(app.until_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.app_is_here", &e))?;
        Ok(())
    }

    async fn app_left(&self, instance: &str) -> Result<(), BlokError> {
        sqlx::query("DELETE FROM blok_studio_apps WHERE instance = $1")
            .bind(instance)
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.app_left", &e))?;
        Ok(())
    }

    async fn apps(&self, now_ms: u64) -> Result<Vec<AppHere>, BlokError> {
        let rows = sqlx::query(
            "SELECT instance, workers, until_ms FROM blok_studio_apps
             WHERE until_ms > $1 ORDER BY instance",
        )
        .bind(to_i64(now_ms))
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.apps", &e))?;
        let err = |e: sqlx::Error| map_sql_err("studio.app_row", &e);
        rows.iter()
            .map(|row| {
                Ok(AppHere {
                    instance: row.try_get("instance").map_err(err)?,
                    workers: row.try_get::<i64, _>("workers").map_err(err)? != 0,
                    until_ms: from_i64(row.try_get("until_ms").map_err(err)?),
                })
            })
            .collect()
    }
}

fn ask_of_row(row: &AnyRow, seal: Option<&JournalSeal>) -> Result<StudioAsk, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("studio.ask_row", &e);
    let int = |col: &str| row.try_get::<i64, _>(col).map_err(err);
    let id: String = row.try_get("id").map_err(err)?;
    let body = opened(seal, &asked(&id), row.try_get("body").map_err(err)?)?;
    Ok(StudioAsk {
        at_ms: from_i64(int("at_ms")?),
        until_ms: from_i64(int("until_ms")?),
        who: row.try_get("who").map_err(err)?,
        method: row.try_get("method").map_err(err)?,
        uri: row.try_get("uri").map_err(err)?,
        idempotency_key: row.try_get("idempotency_key").map_err(err)?,
        body,
        again: int("again")? != 0,
        for_app: row.try_get("for_app").map_err(err)?,
        tries: u32::try_from(int("tries")?).unwrap_or(u32::MAX),
        id,
    })
}
