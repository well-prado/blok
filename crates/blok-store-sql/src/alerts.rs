//! `blok_alerting::AlertStore` over `SqlStore` (CLOUD-16): alerts in `blok_tsdb_alerts`, silences
//! in `blok_tsdb_silences` (host migration 17), in the project database next to the journal.

use async_trait::async_trait;
use blok_alerting::{Alert, AlertStore, Silence};
use blok_domain::BlokError;
use sqlx::any::AnyRow;
use sqlx::{Connection, Row};

use crate::store::{SqlStore, map_json_err, map_sql_err};

#[async_trait]
impl AlertStore for SqlStore {
    async fn load_alerts(&self) -> Result<Vec<Alert>, BlokError> {
        let rows =
            sqlx::query("SELECT alert_json FROM blok_tsdb_alerts ORDER BY rule, fingerprint")
                .fetch_all(&mut *self.conn().await?)
                .await
                .map_err(|e| map_sql_err("alerts.load", &e))?;
        rows.iter()
            .map(|row| {
                let raw: String = row
                    .try_get("alert_json")
                    .map_err(|e| map_sql_err("alerts.load.row", &e))?;
                serde_json::from_str(&raw).map_err(|e| map_json_err("alerts.load.json", &e))
            })
            .collect()
    }

    async fn save_alerts(
        &self,
        upserts: &[Alert],
        removed: &[(String, String)],
    ) -> Result<(), BlokError> {
        let err = |op: &str, e: &sqlx::Error| map_sql_err(op, e);
        let mut conn = self.conn().await?;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| err("alerts.save.begin", &e))?;
        for (rule, fingerprint) in removed {
            sqlx::query("DELETE FROM blok_tsdb_alerts WHERE rule = $1 AND fingerprint = $2")
                .bind(rule)
                .bind(fingerprint)
                .execute(&mut *tx)
                .await
                .map_err(|e| err("alerts.delete", &e))?;
        }
        for alert in upserts {
            let json =
                serde_json::to_string(alert).map_err(|e| map_json_err("alerts.save.json", &e))?;
            sqlx::query(
                "INSERT INTO blok_tsdb_alerts (rule, fingerprint, state, alert_json, updated_at_ms)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (rule, fingerprint) DO UPDATE SET
                    state = EXCLUDED.state,
                    alert_json = EXCLUDED.alert_json,
                    updated_at_ms = EXCLUDED.updated_at_ms",
            )
            .bind(&alert.rule)
            .bind(&alert.fingerprint)
            .bind(alert.state.as_str())
            .bind(json)
            .bind(alert.last_seen_at.max(alert.resolved_at.unwrap_or(0)))
            .execute(&mut *tx)
            .await
            .map_err(|e| err("alerts.upsert", &e))?;
        }
        tx.commit().await.map_err(|e| err("alerts.save.commit", &e))
    }

    async fn list_silences(&self) -> Result<Vec<Silence>, BlokError> {
        let rows = sqlx::query(
            "SELECT id, matchers_json, starts_at_ms, ends_at_ms, created_by, comment, updated_at_ms
             FROM blok_tsdb_silences ORDER BY starts_at_ms, id",
        )
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("silences.list", &e))?;
        rows.iter().map(decode_silence).collect()
    }

    async fn put_silence(&self, silence: &Silence) -> Result<(), BlokError> {
        let matchers = serde_json::to_string(&silence.matchers)
            .map_err(|e| map_json_err("silences.put.json", &e))?;
        sqlx::query(
            "INSERT INTO blok_tsdb_silences
                (id, matchers_json, starts_at_ms, ends_at_ms, created_by, comment, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (id) DO UPDATE SET
                matchers_json = EXCLUDED.matchers_json,
                starts_at_ms = EXCLUDED.starts_at_ms,
                ends_at_ms = EXCLUDED.ends_at_ms,
                created_by = EXCLUDED.created_by,
                comment = EXCLUDED.comment,
                updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(&silence.id)
        .bind(matchers)
        .bind(silence.starts_at)
        .bind(silence.ends_at)
        .bind(&silence.created_by)
        .bind(&silence.comment)
        .bind(silence.updated_at)
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("silences.put", &e))?;
        Ok(())
    }

    async fn expire_silence(&self, id: &str, at_ms: i64) -> Result<bool, BlokError> {
        let mut conn = self.conn().await?;
        let found = sqlx::query("SELECT id FROM blok_tsdb_silences WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| map_sql_err("silences.expire.find", &e))?;
        if found.is_none() {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE blok_tsdb_silences SET
                starts_at_ms = CASE WHEN starts_at_ms > $2 THEN $2 ELSE starts_at_ms END,
                ends_at_ms = $2,
                updated_at_ms = $2
             WHERE id = $1 AND ends_at_ms > $2",
        )
        .bind(id)
        .bind(at_ms)
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("silences.expire", &e))?;
        Ok(true)
    }

    async fn delete_expired_silences(&self, before_ms: i64) -> Result<u64, BlokError> {
        let done = sqlx::query("DELETE FROM blok_tsdb_silences WHERE ends_at_ms < $1")
            .bind(before_ms)
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("silences.delete_expired", &e))?;
        Ok(done.rows_affected())
    }
}

fn decode_silence(row: &AnyRow) -> Result<Silence, BlokError> {
    let get_text = |name: &str| -> Result<String, BlokError> {
        row.try_get(name)
            .map_err(|e| map_sql_err("silences.row", &e))
    };
    let get_ms = |name: &str| -> Result<i64, BlokError> {
        row.try_get(name)
            .map_err(|e| map_sql_err("silences.row", &e))
    };
    let matchers = serde_json::from_str(&get_text("matchers_json")?)
        .map_err(|e| map_json_err("silences.row.matchers", &e))?;
    Ok(Silence {
        id: get_text("id")?,
        matchers,
        starts_at: get_ms("starts_at_ms")?,
        ends_at: get_ms("ends_at_ms")?,
        created_by: get_text("created_by")?,
        comment: get_text("comment")?,
        updated_at: get_ms("updated_at_ms")?,
    })
}
