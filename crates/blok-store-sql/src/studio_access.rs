//! Studio's keys, sessions and record of actions (BLOK-454).

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::studio_access::{ActSearch, Permission, StudioAccess, StudioAct, StudioKey};
use sqlx::Row;
use sqlx::any::AnyRow;

use crate::store::{SqlStore, from_i64, map_sql_err, to_i64};

/// A key in use writes its last use this often.
const USED_EVERY_MS: u64 = 60_000;

const KEY: &str = "SELECT k.id, k.name, k.can, k.created_at_ms, k.created_by, k.expires_at_ms,
    k.cancelled_at_ms, k.cancelled_by, k.last_used_at_ms FROM blok_studio_keys k";

#[async_trait]
impl StudioAccess for SqlStore {
    async fn add_key(&self, key: &StudioKey, secret_hash: &str) -> Result<(), BlokError> {
        let can: Vec<&str> = key.can.iter().map(|p| p.as_str()).collect();
        sqlx::query(
            "INSERT INTO blok_studio_keys
                (id, secret_hash, name, can, created_at_ms, created_by, expires_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&key.id)
        .bind(secret_hash)
        .bind(&key.name)
        .bind(can.join(" "))
        .bind(to_i64(key.created_at_ms))
        .bind(&key.created_by)
        .bind(key.expires_at_ms.map(to_i64))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.add_key", &e))?;
        Ok(())
    }

    async fn keys(&self) -> Result<Vec<StudioKey>, BlokError> {
        let sql = sqlx::AssertSqlSafe(format!("{KEY} ORDER BY k.created_at_ms DESC, k.id"));
        let rows = sqlx::query(sql).fetch_all(&mut *self.conn().await?).await;
        let rows = rows.map_err(|e| map_sql_err("studio.keys", &e))?;
        rows.iter().map(key_of_row).collect()
    }

    async fn key_of(&self, secret_hash: &str) -> Result<Option<StudioKey>, BlokError> {
        let sql = sqlx::AssertSqlSafe(format!("{KEY} WHERE k.secret_hash = $1"));
        let row = sqlx::query(sql)
            .bind(secret_hash)
            .fetch_optional(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.key_of", &e))?;
        row.as_ref().map(key_of_row).transpose()
    }

    async fn cancel_key(&self, id: &str, by: Option<&str>, now_ms: u64) -> Result<bool, BlokError> {
        let done = sqlx::query(
            "UPDATE blok_studio_keys SET cancelled_at_ms = $2, cancelled_by = $3
             WHERE id = $1 AND cancelled_at_ms IS NULL",
        )
        .bind(id)
        .bind(to_i64(now_ms))
        .bind(by)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.cancel_key", &e))?;
        Ok(done.rows_affected() > 0)
    }

    async fn key_used(&self, id: &str, now_ms: u64) -> Result<(), BlokError> {
        sqlx::query(
            "UPDATE blok_studio_keys SET last_used_at_ms = $2
             WHERE id = $1 AND (last_used_at_ms IS NULL OR last_used_at_ms < $3)",
        )
        .bind(id)
        .bind(to_i64(now_ms))
        .bind(to_i64(now_ms.saturating_sub(USED_EVERY_MS)))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.key_used", &e))?;
        Ok(())
    }

    async fn add_session(
        &self,
        session_hash: &str,
        key_id: &str,
        (now_ms, until_ms): (u64, u64),
    ) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_studio_sessions (session_hash, key_id, created_at_ms, expires_at_ms)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(session_hash)
        .bind(key_id)
        .bind(to_i64(now_ms))
        .bind(to_i64(until_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.add_session", &e))?;
        Ok(())
    }

    async fn key_of_session(
        &self,
        session_hash: &str,
        now_ms: u64,
    ) -> Result<Option<StudioKey>, BlokError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "{KEY} JOIN blok_studio_sessions s ON s.key_id = k.id
             WHERE s.session_hash = $1 AND s.expires_at_ms > $2"
        ));
        let row = sqlx::query(sql)
            .bind(session_hash)
            .bind(to_i64(now_ms))
            .fetch_optional(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.key_of_session", &e))?;
        row.as_ref().map(key_of_row).transpose()
    }

    async fn end_session(&self, session_hash: &str) -> Result<(), BlokError> {
        sqlx::query("DELETE FROM blok_studio_sessions WHERE session_hash = $1")
            .bind(session_hash)
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.end_session", &e))?;
        Ok(())
    }

    async fn failures(&self, caller: &str, window_ms: u64) -> Result<u32, BlokError> {
        let tries: Option<i64> = sqlx::query_scalar(
            "SELECT tries FROM blok_studio_failures WHERE caller = $1 AND window_ms = $2",
        )
        .bind(caller)
        .bind(to_i64(window_ms))
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.failures", &e))?;
        Ok(u32::try_from(tries.unwrap_or(0)).unwrap_or(u32::MAX))
    }

    async fn add_failure(&self, caller: &str, window_ms: u64) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_studio_failures (caller, window_ms, tries) VALUES ($1, $2, 1)
             ON CONFLICT (caller, window_ms)
             DO UPDATE SET tries = blok_studio_failures.tries + 1",
        )
        .bind(caller)
        .bind(to_i64(window_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.add_failure", &e))?;
        Ok(())
    }

    async fn begin_act(&self, act: &StudioAct) -> Result<(), BlokError> {
        sqlx::query(
            "INSERT INTO blok_studio_acts (id, at_ms, who, key_id, action, target, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&act.id)
        .bind(to_i64(act.at_ms))
        .bind(&act.who)
        .bind(&act.key_id)
        .bind(&act.action)
        // Postgres takes no NUL in a text.
        .bind(act.target.replace('\0', ""))
        .bind(act.status.map(i64::from))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.begin_act", &e))?;
        Ok(())
    }

    async fn end_act(&self, id: &str, status: u16) -> Result<(), BlokError> {
        sqlx::query("UPDATE blok_studio_acts SET status = $2 WHERE id = $1")
            .bind(id)
            .bind(i64::from(status))
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("studio.end_act", &e))?;
        Ok(())
    }

    async fn acts(&self, search: &ActSearch) -> Result<Vec<StudioAct>, BlokError> {
        let (at, id) = search.before.clone().unwrap_or((u64::MAX, String::new()));
        let rows = sqlx::query(
            "SELECT id, at_ms, who, key_id, action, target, status FROM blok_studio_acts
             WHERE (at_ms < $1 OR (at_ms = $1 AND id < $2))
               AND ($3 = '' OR key_id = $3)
             ORDER BY at_ms DESC, id DESC LIMIT $4",
        )
        .bind(to_i64(at))
        .bind(id)
        .bind(search.key_id.clone().unwrap_or_default())
        .bind(i64::from(search.limit))
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("studio.acts", &e))?;
        rows.iter().map(act_of_row).collect()
    }
}

fn key_of_row(row: &AnyRow) -> Result<StudioKey, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("studio.key_row", &e);
    let time = |col: &str| row.try_get::<Option<i64>, _>(col).map_err(err);
    let can: String = row.try_get("can").map_err(err)?;
    Ok(StudioKey {
        id: row.try_get("id").map_err(err)?,
        name: row.try_get("name").map_err(err)?,
        // One this version does not know gives nothing.
        can: can.split(' ').filter_map(Permission::parse).collect(),
        created_at_ms: from_i64(row.try_get("created_at_ms").map_err(err)?),
        created_by: row.try_get("created_by").map_err(err)?,
        expires_at_ms: time("expires_at_ms")?.map(from_i64),
        cancelled_at_ms: time("cancelled_at_ms")?.map(from_i64),
        cancelled_by: row.try_get("cancelled_by").map_err(err)?,
        last_used_at_ms: time("last_used_at_ms")?.map(from_i64),
    })
}

fn act_of_row(row: &AnyRow) -> Result<StudioAct, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("studio.act_row", &e);
    let status: Option<i64> = row.try_get("status").map_err(err)?;
    Ok(StudioAct {
        id: row.try_get("id").map_err(err)?,
        at_ms: from_i64(row.try_get("at_ms").map_err(err)?),
        who: row.try_get("who").map_err(err)?,
        key_id: row.try_get("key_id").map_err(err)?,
        action: row.try_get("action").map_err(err)?,
        target: row.try_get("target").map_err(err)?,
        status: status.and_then(|s| u16::try_from(s).ok()),
    })
}
