//! Port 2/6: `IdempotencyStore` implementation over `SqlStore` (`S9 §8`: includes `runtime_kind`),
//! and the HTTP `Idempotency-Key` records (`IdempotencyKeys`, ADR 0028) in the same table.

use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::IdempotencyStore;
use blok_http::{IdempotencyKeys, KeySlot};
use serde_json::Value;
use sqlx::AssertSqlSafe;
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

/// `runtime_kind` of the HTTP `Idempotency-Key` records, apart from the engine's step results.
const HTTP_KEYS: &str = "http.trigger";

/// Expired records are swept at most this often per process, off the request path.
const SWEEP_EVERY_MS: u64 = 60_000;
static LAST_SWEEP_MS: AtomicU64 = AtomicU64::new(0);

const SLOT: &str = "workflow = $1 AND step_id = $2 AND runtime_kind = $3 AND idem_key = $4";

/// ADR 0028: one row per key in `blok_idempotency`; a pending record has no expiry, so only a
/// settled answer runs out; every change compares the text it replaces.
#[async_trait]
impl IdempotencyKeys for SqlStore {
    async fn claim(
        &self,
        slot: &KeySlot,
        record: &str,
        now_ms: u64,
    ) -> Result<Option<String>, BlokError> {
        self.sweep_expired(now_ms);
        let mut conn = self.conn().await?;
        // Twice: a key released between the insert and the read is free again.
        for _ in 0..2 {
            let stored = sqlx::query(
                "INSERT INTO blok_idempotency
                    (workflow, step_id, runtime_kind, idem_key, value_json, expires_at_ms)
                 VALUES ($1, $2, $3, $4, $5, NULL)
                 ON CONFLICT (workflow, step_id, runtime_kind, idem_key) DO UPDATE SET
                    value_json = EXCLUDED.value_json,
                    expires_at_ms = NULL
                 WHERE blok_idempotency.expires_at_ms IS NOT NULL
                   AND blok_idempotency.expires_at_ms <= $6",
            )
            .bind(&slot.workflow)
            .bind(&slot.route)
            .bind(HTTP_KEYS)
            .bind(&slot.key)
            .bind(record)
            .bind(to_i64(now_ms))
            .execute(&mut *conn)
            .await
            .map_err(|e| map_sql_err("idempotency.claim", &e))?;
            if stored.rows_affected() > 0 {
                return Ok(None);
            }
            let held: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT value_json FROM blok_idempotency WHERE {SLOT}"
            )))
            .bind(&slot.workflow)
            .bind(&slot.route)
            .bind(HTTP_KEYS)
            .bind(&slot.key)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| map_sql_err("idempotency.claim.read", &e))?;
            if held.is_some() {
                return Ok(held);
            }
        }
        Err(BlokError::unexpected(
            "An Idempotency-Key record kept changing while it was claimed.",
            "store.sql",
        ))
    }

    async fn settle(
        &self,
        slot: &KeySlot,
        held: &str,
        record: &str,
        expires_at_ms: u64,
    ) -> Result<bool, BlokError> {
        let res = sqlx::query(AssertSqlSafe(format!(
            "UPDATE blok_idempotency SET value_json = $6, expires_at_ms = $7
             WHERE {SLOT} AND value_json = $5"
        )))
        .bind(&slot.workflow)
        .bind(&slot.route)
        .bind(HTTP_KEYS)
        .bind(&slot.key)
        .bind(held)
        .bind(record)
        .bind(to_i64(expires_at_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("idempotency.settle", &e))?;
        Ok(res.rows_affected() > 0)
    }

    async fn release(&self, slot: &KeySlot, held: &str) -> Result<bool, BlokError> {
        let res = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM blok_idempotency WHERE {SLOT} AND value_json = $5"
        )))
        .bind(&slot.workflow)
        .bind(&slot.route)
        .bind(HTTP_KEYS)
        .bind(&slot.key)
        .bind(held)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("idempotency.release", &e))?;
        Ok(res.rows_affected() > 0)
    }
}

impl SqlStore {
    /// Deletes expired records (keys and step results) in the background, once a minute at most.
    fn sweep_expired(&self, now_ms: u64) {
        let last = LAST_SWEEP_MS.load(Ordering::Relaxed);
        if now_ms < last.saturating_add(SWEEP_EVERY_MS)
            || LAST_SWEEP_MS
                .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let store = self.clone();
        // A failed sweep is retried a minute later; nothing waits on it.
        drop(tokio::spawn(async move {
            drop(IdempotencyStore::purge_expired(&store, now_ms).await);
        }));
    }
}
