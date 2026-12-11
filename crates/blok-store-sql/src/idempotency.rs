//! Port 2/6: `IdempotencyStore` implementation over `SqlStore` (`S9 §8`: includes `runtime_kind`).

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::IdempotencyStore;
use serde_json::Value;
use sqlx::Row;

use crate::store::{SqlStore, map_json_err, map_sql_err, to_i64};

#[async_trait]
impl IdempotencyStore for SqlStore {
    async fn get(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<Option<Value>, BlokError> {
        let row = sqlx::query(
            "SELECT value_json FROM blok_idempotency
             WHERE workflow = $1 AND step_id = $2 AND runtime_kind = $3 AND idem_key = $4
               AND (expires_at_ms IS NULL OR expires_at_ms > $5)",
        )
        .bind(workflow)
        .bind(step_id)
        .bind(runtime_kind)
        .bind(key)
        .bind(to_i64(now_ms))
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("idempotency.get", &e))?;

        match row {
            None => Ok(None),
            Some(r) => {
                let raw: String = r
                    .try_get("value_json")
                    .map_err(|e| map_sql_err("idempotency.get.row", &e))?;
                let val =
                    serde_json::from_str(&raw).map_err(|e| map_json_err("idempotency.get", &e))?;
                Ok(Some(val))
            }
        }
    }

    async fn set(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        value: &Value,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), BlokError> {
        let value_json =
            serde_json::to_string(value).map_err(|e| map_json_err("idempotency.set", &e))?;
        let expires_at = ttl_ms.map(|ttl| to_i64(now_ms.saturating_add(ttl)));
        sqlx::query(
            "INSERT INTO blok_idempotency
                (workflow, step_id, runtime_kind, idem_key, value_json, expires_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (workflow, step_id, runtime_kind, idem_key) DO UPDATE SET
                value_json = EXCLUDED.value_json,
                expires_at_ms = EXCLUDED.expires_at_ms",
        )
        .bind(workflow)
        .bind(step_id)
        .bind(runtime_kind)
        .bind(key)
        .bind(value_json)
        .bind(expires_at)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("idempotency.set", &e))?;
        Ok(())
    }

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError> {
        let res = sqlx::query(
            "DELETE FROM blok_idempotency
             WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= $1",
        )
        .bind(to_i64(now_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("idempotency.purge_expired", &e))?;
        Ok(res.rows_affected())
    }
}
