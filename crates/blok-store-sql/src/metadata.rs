//! Port 6/6: `StudioMetadataStore` implementation over `SqlStore` (unified scoped KV).

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::{MetadataRecord, SqlExpect, SqlStatement, StudioMetadataStore};
use serde_json::{Value, json};
use sqlx::Row;

use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64};

#[async_trait]
impl StudioMetadataStore for SqlStore {
    async fn put(&self, record: &MetadataRecord) -> Result<(), BlokError> {
        let value_json =
            serde_json::to_string(&record.value).map_err(|e| map_json_err("metadata.put", &e))?;
        sqlx::query(
            "INSERT INTO blok_studio_metadata (namespace, meta_key, value_json, updated_at_ms)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (namespace, meta_key) DO UPDATE SET
                value_json = EXCLUDED.value_json,
                updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(&record.namespace)
        .bind(&record.key)
        .bind(value_json)
        .bind(to_i64(record.updated_at_ms))
        .execute(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("metadata.put", &e))?;
        Ok(())
    }

    async fn get(&self, namespace: &str, key: &str) -> Result<Option<MetadataRecord>, BlokError> {
        let row = sqlx::query(
            "SELECT namespace, meta_key, value_json, updated_at_ms
             FROM blok_studio_metadata WHERE namespace = $1 AND meta_key = $2",
        )
        .bind(namespace)
        .bind(key)
        .fetch_optional(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("metadata.get", &e))?;
        row.as_ref().map(decode_metadata_row).transpose()
    }

    async fn list(&self, namespace: &str) -> Result<Vec<MetadataRecord>, BlokError> {
        let rows = sqlx::query(
            "SELECT namespace, meta_key, value_json, updated_at_ms
             FROM blok_studio_metadata WHERE namespace = $1 ORDER BY meta_key ASC",
        )
        .bind(namespace)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("metadata.list", &e))?;
        rows.iter().map(decode_metadata_row).collect()
    }

    async fn delete(&self, namespace: &str, key: &str) -> Result<bool, BlokError> {
        let res =
            sqlx::query("DELETE FROM blok_studio_metadata WHERE namespace = $1 AND meta_key = $2")
                .bind(namespace)
                .bind(key)
                .execute(&mut *self.conn().await?)
                .await
                .map_err(|e| map_sql_err("metadata.delete", &e))?;
        Ok(res.rows_affected() > 0)
    }

    async fn replace(&self, was: &Value, record: &MetadataRecord) -> Result<bool, BlokError> {
        let res = sqlx::query(REPLACE)
            .bind(&record.namespace)
            .bind(&record.key)
            .bind(was.to_string())
            .bind(record.value.to_string())
            .bind(to_i64(record.updated_at_ms))
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("metadata.replace", &e))?;
        Ok(res.rows_affected() > 0)
    }

    fn replacing(&self, was: &Value, record: &MetadataRecord) -> Option<SqlStatement> {
        Some(SqlStatement {
            sql: REPLACE.to_owned(),
            params: vec![
                json!(record.namespace),
                json!(record.key),
                json!(was.to_string()),
                json!(record.value.to_string()),
                json!(record.updated_at_ms),
            ],
            expect: Some(SqlExpect { rows: 1 }),
        })
    }
}

/// A record's value is always written as `serde_json` writes it, so equal values are equal text.
const REPLACE: &str = "UPDATE blok_studio_metadata SET value_json = $4, updated_at_ms = $5
     WHERE namespace = $1 AND meta_key = $2 AND value_json = $3";

fn decode_metadata_row(row: &sqlx::any::AnyRow) -> Result<MetadataRecord, BlokError> {
    let raw: String = row
        .try_get("value_json")
        .map_err(|e| map_sql_err("metadata.row.val", &e))?;
    let value = serde_json::from_str(&raw).map_err(|e| map_json_err("metadata.row", &e))?;
    Ok(MetadataRecord {
        namespace: row
            .try_get("namespace")
            .map_err(|e| map_sql_err("metadata.row.ns", &e))?,
        key: row
            .try_get("meta_key")
            .map_err(|e| map_sql_err("metadata.row.key", &e))?,
        value,
        updated_at_ms: from_i64(
            row.try_get("updated_at_ms")
                .map_err(|e| map_sql_err("metadata.row.ts", &e))?,
        ),
    })
}
