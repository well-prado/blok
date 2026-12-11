//! Port 3/6: `ConcurrencyLeaseStore` implementation over `SqlStore` (also powers distributed cron).

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::ConcurrencyLeaseStore;
use sqlx::{Connection, Row};

use crate::store::{SqlStore, map_sql_err, to_i64, u32_from_i64};

#[async_trait]
impl ConcurrencyLeaseStore for SqlStore {
    async fn acquire(
        &self,
        scope: &str,
        key: &str,
        limit: u32,
        owner_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        if limit == 0 {
            return Ok(false);
        }
        let expires_at = to_i64(now_ms.saturating_add(lease_ms));
        let mut conn = self.conn().await?;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| map_sql_err("leases.acquire.begin", &e))?;

        lock_and_prune_leases(&mut tx, self.is_postgres, scope, key, now_ms).await?;

        let renewed = sqlx::query(
            "UPDATE blok_leases SET expires_at_ms = $1
             WHERE scope = $2 AND lease_key = $3 AND owner_id = $4",
        )
        .bind(expires_at)
        .bind(scope)
        .bind(key)
        .bind(owner_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("leases.acquire.renew", &e))?;
        if renewed.rows_affected() > 0 {
            tx.commit()
                .await
                .map_err(|e| map_sql_err("leases.acquire.commit", &e))?;
            return Ok(true);
        }

        let active: i64 = sqlx::query(
            "SELECT COUNT(*) AS cnt FROM blok_leases WHERE scope = $1 AND lease_key = $2",
        )
        .bind(scope)
        .bind(key)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| map_sql_err("leases.acquire.count", &e))?
        .try_get("cnt")
        .map_err(|e| map_sql_err("leases.acquire.cnt", &e))?;
        if active >= i64::from(limit) {
            return Ok(false);
        }

        sqlx::query(
            "INSERT INTO blok_leases (scope, lease_key, owner_id, expires_at_ms)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(scope)
        .bind(key)
        .bind(owner_id)
        .bind(expires_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sql_err("leases.acquire.insert", &e))?;
        tx.commit()
            .await
            .map_err(|e| map_sql_err("leases.acquire.commit", &e))?;
        Ok(true)
    }

    async fn release(&self, scope: &str, key: &str, owner_id: &str) -> Result<(), BlokError> {
        sqlx::query(
            "DELETE FROM blok_leases WHERE scope = $1 AND lease_key = $2 AND owner_id = $3",
        )
        .bind(scope)
        .bind(key)
        .bind(owner_id)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("leases.release", &e))?;
        Ok(())
    }

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError> {
        let res = sqlx::query("DELETE FROM blok_leases WHERE expires_at_ms <= $1")
            .bind(to_i64(now_ms))
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("leases.purge_expired", &e))?;
        Ok(res.rows_affected())
    }

    async fn active_count(&self, scope: &str, key: &str, now_ms: u64) -> Result<u32, BlokError> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS cnt FROM blok_leases
             WHERE scope = $1 AND lease_key = $2 AND expires_at_ms > $3",
        )
        .bind(scope)
        .bind(key)
        .bind(to_i64(now_ms))
        .fetch_one(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("leases.active_count", &e))?;
        let cnt: i64 = row
            .try_get("cnt")
            .map_err(|e| map_sql_err("leases.active_count.cnt", &e))?;
        Ok(u32_from_i64(cnt))
    }
}

async fn lock_and_prune_leases(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    is_postgres: bool,
    scope: &str,
    key: &str,
    now_ms: u64,
) -> Result<(), BlokError> {
    if is_postgres {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
            .bind(scope)
            .bind(key)
            .execute(&mut **tx)
            .await
            .map_err(|e| map_sql_err("leases.acquire.lock", &e))?;
    }
    sqlx::query(
        "DELETE FROM blok_leases WHERE scope = $1 AND lease_key = $2 AND expires_at_ms <= $3",
    )
    .bind(scope)
    .bind(key)
    .bind(to_i64(now_ms))
    .execute(&mut **tx)
    .await
    .map_err(|e| map_sql_err("leases.acquire.cleanup", &e))?;
    Ok(())
}
