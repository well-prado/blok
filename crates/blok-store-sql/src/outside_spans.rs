//! Spans outside services send over OTLP (CLOUD-15), kept by trace id in
//! `blok_trace_external_spans` next to the runs' own spans; retention ages them by arrival.
//!
//! Unlike run spans they are written at once, not queued: they arrive on the ingest endpoint, off
//! every app route, and the exporter that sent them retries when the write fails.

use blok_domain::BlokError;
use blok_engine::ExternalSpan;
use serde_json::{Map, Value};
use sqlx::any::AnyRow;
use sqlx::{AssertSqlSafe, Connection, Row};

use crate::store::{SqlStore, from_i64, map_json_err, map_sql_err, to_i64};
use crate::trace::{is_too_large, placeholders};

/// Columns a span takes, and spans per statement: 12 × 64 parameters stays under every SQLite's
/// limit (999 before 3.32).
const WIDTH: usize = 12;
const ROWS_PER_STATEMENT: usize = 64;

/// Keeps `spans` in one transaction; a span already kept (same trace and span id) stays as it was.
pub(crate) async fn insert(store: &SqlStore, spans: &[ExternalSpan]) -> Result<(), BlokError> {
    if spans.is_empty() {
        return Ok(());
    }
    let mut conn = store.conn().await?;
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| map_sql_err("external_spans.begin", &e))?;
    for chunk in spans.chunks(ROWS_PER_STATEMENT) {
        insert_chunk(&mut tx, chunk).await?;
    }
    tx.commit()
        .await
        .map_err(|e| map_sql_err("external_spans.commit", &e))
}

async fn insert_chunk(
    conn: &mut sqlx::AnyConnection,
    spans: &[ExternalSpan],
) -> Result<(), BlokError> {
    // `WHERE true`: SQLite reads `ON CONFLICT` after a bare `SELECT ... FROM` as a join clause.
    let sql = format!(
        "INSERT INTO blok_trace_external_spans
            (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano,
             end_unix_nano, status_code, status_message, attributes_json, received_at_ms)
         SELECT * FROM (VALUES {}) AS v WHERE true
         ON CONFLICT (trace_id, span_id) DO NOTHING",
        placeholders(spans.len(), WIDTH)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for span in spans {
        let attributes = serde_json::to_string(&span.attributes)
            .map_err(|e| map_json_err("external_spans.attributes", &e))?;
        query = query
            .bind(span.trace_id.clone())
            .bind(span.span_id.clone())
            .bind(span.parent_span_id.clone())
            .bind(span.service.clone())
            .bind(span.name.clone())
            .bind(i64::from(span.kind))
            .bind(to_i64(span.start_unix_nano))
            .bind(to_i64(span.end_unix_nano))
            .bind(i64::from(span.status_code))
            .bind(span.status_message.clone())
            .bind(attributes)
            .bind(to_i64(span.received_at_ms));
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("external_spans.insert", &e))?;
    Ok(())
}

/// The outside spans of `trace_id`, oldest first, at most `limit`.
pub(crate) async fn list(
    store: &SqlStore,
    trace_id: &str,
    limit: u32,
) -> Result<Vec<ExternalSpan>, BlokError> {
    let rows = sqlx::query(
        "SELECT trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano,
                end_unix_nano, status_code, status_message, attributes_json, received_at_ms
         FROM blok_trace_external_spans WHERE trace_id = $1
         ORDER BY start_unix_nano ASC, span_id ASC LIMIT $2",
    )
    .bind(trace_id)
    .bind(i64::from(limit))
    .fetch_all(&mut *store.conn().await?)
    .await
    .map_err(|e| map_sql_err("external_spans.list", &e))?;
    rows.iter().map(external_span).collect()
}

fn external_span(r: &AnyRow) -> Result<ExternalSpan, BlokError> {
    let col = |e: sqlx::Error| map_sql_err("external_spans.row", &e);
    let small = |name: &str| -> Result<u8, BlokError> {
        let raw: i64 = r.try_get(name).map_err(col)?;
        Ok(u8::try_from(raw).unwrap_or_default())
    };
    let raw: String = r.try_get("attributes_json").map_err(col)?;
    let attributes: Map<String, Value> = if is_too_large(&raw) {
        Map::new()
    } else {
        serde_json::from_str(&raw).map_err(|e| map_json_err("external_spans.attributes", &e))?
    };
    Ok(ExternalSpan {
        trace_id: r.try_get("trace_id").map_err(col)?,
        span_id: r.try_get("span_id").map_err(col)?,
        parent_span_id: r.try_get("parent_span_id").map_err(col)?,
        service: r.try_get("service").map_err(col)?,
        name: r.try_get("name").map_err(col)?,
        kind: small("kind")?,
        start_unix_nano: from_i64(r.try_get("start_unix_nano").map_err(col)?),
        end_unix_nano: from_i64(r.try_get("end_unix_nano").map_err(col)?),
        status_code: small("status_code")?,
        status_message: r.try_get("status_message").map_err(col)?,
        attributes,
        received_at_ms: from_i64(r.try_get("received_at_ms").map_err(col)?),
    })
}
