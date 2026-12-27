//! A stream whose records come from a message broker (`trigger.stream.source`, ADR 0061). A node
//! listens to the broker and calls `ctx.deliver(messages, cursor)`; the host appends the messages
//! to the stream and moves the source's cursor in one transaction, and only then answers, so the
//! node acknowledges a message to its broker once the project database holds it. A crash before
//! that leaves the message at the broker; a crash after it finds the message's id in the stream.
//!
//! One replica listens per stream: it holds the row of `blok_stream_sources` by a lease, and a
//! delivery by one that lost it is rolled back whole.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ports::{CODE_SQL_EXPECT_FAILED, SqlExpect, SqlGateway, SqlStatement};
use crate::stdlib_db::{cell, first_row, statement};
use crate::streams::{Append, batch_statements, int, partition_of, text, u32_cell, u64_cell};

/// The listener no longer holds the stream: another replica listens now.
pub const CODE_SOURCE_LOST: &str = "source_lost";

/// One message of a broker, as a node hands it to `ctx.deliver`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceMessage {
    /// Unique in the stream and the same each time the broker sends this message: one the stream
    /// already holds is left out.
    pub id: String,
    /// Messages of one key run in the order they came.
    #[serde(default)]
    pub key: Option<String>,
    /// For a message with no key: what keeps its order among others (a Kafka partition).
    #[serde(default)]
    pub order_by: Option<String>,
    /// The workflow's `${request.body}`.
    pub value: Value,
}

/// Where a source's messages go.
#[async_trait]
pub trait MessageSink: Send + Sync + std::fmt::Debug {
    /// Stores the messages and the cursor past them; how many were new.
    async fn deliver(
        &self,
        messages: &[SourceMessage],
        cursor: Option<&Value>,
    ) -> Result<u64, BlokError>;
}

/// What a source's call is lent: where its messages go, and where it left off.
#[derive(Debug, Clone)]
pub struct SourceFeed {
    pub sink: Arc<dyn MessageSink>,
    /// The cursor of its last delivery (`ctx.cursor`); null before the first.
    pub cursor: Value,
}

const DECLARE: &str = "INSERT INTO blok_stream_sources (stream, node, updated_at_ms)
    VALUES ($1, $2, $3)
    ON CONFLICT (stream) DO UPDATE SET node = excluded.node, updated_at_ms = excluded.updated_at_ms,
        cursor_json = CASE WHEN blok_stream_sources.node = excluded.node
            THEN blok_stream_sources.cursor_json ELSE NULL END";

/// Declares the stream's source; one that changed its node starts with no cursor.
pub async fn declare_source(
    db: &dyn SqlGateway,
    stream: &str,
    node: &str,
    now_ms: u64,
) -> Result<(), BlokError> {
    let params = vec![json!(stream), json!(node), json!(int(now_ms))];
    db.run(&[statement(DECLARE, params)]).await?;
    Ok(())
}

const PLAN_FIRST: &str = "UPDATE blok_stream_sources SET next_at_ms = $2, next_for = $3
    WHERE stream = $1 AND (next_at_ms IS NULL OR next_for IS NULL OR next_for <> $3)";

/// A source that polls and was never called with `first.inputs` is due at `first.at_ms`: an app
/// stopped before that call ended must wake for it.
pub async fn plan_first_call(
    db: &dyn SqlGateway,
    stream: &str,
    first: &NextCall,
) -> Result<(), BlokError> {
    let params = vec![json!(stream), json!(int(first.at_ms)), json!(first.inputs)];
    db.run(&[statement(PLAN_FIRST, params)]).await?;
    Ok(())
}

/// What a listener knows of its source once it holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldSource {
    pub cursor: Value,
    /// Failed calls since the last one that delivered or ended well.
    pub attempts: u32,
    /// When a source that polls asked to be called again.
    pub next: Option<NextCall>,
}

/// When to call a source that polls again (BLOK-472), for the inputs it was called with: with
/// other inputs it is called at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextCall {
    pub at_ms: u64,
    /// Names the node, its inputs and its connections.
    pub inputs: String,
}

const CLAIM: &str = "UPDATE blok_stream_sources SET owner = $2, lease_until_ms = $3
    WHERE stream = $1
      AND (owner IS NULL OR owner = $2 OR lease_until_ms IS NULL OR lease_until_ms <= $4)
    RETURNING cursor_json, attempts, next_at_ms, next_for";

/// Takes (or renews) the source for `lease_ms`, unless another listener's lease is still on.
pub async fn claim_source(
    db: &dyn SqlGateway,
    (stream, owner): (&str, &str),
    lease_ms: u64,
    now_ms: u64,
) -> Result<Option<HeldSource>, BlokError> {
    let until = int(now_ms.saturating_add(lease_ms));
    let params = vec![
        json!(stream),
        json!(owner),
        json!(until),
        json!(int(now_ms)),
    ];
    let done = db.run(&[statement(CLAIM, params)]).await?;
    let Some(row) = first_row(&done, 0) else {
        return Ok(None);
    };
    let cursor = text(row, "cursor_json").and_then(|raw| serde_json::from_str(&raw).ok());
    Ok(Some(HeldSource {
        cursor: cursor.unwrap_or(Value::Null),
        attempts: u32_cell(row, "attempts"),
        next: cell(row, "next_at_ms")
            .and_then(|at| u64::try_from(at).ok())
            .map(|at_ms| NextCall {
                at_ms,
                inputs: text(row, "next_for").unwrap_or_default(),
            }),
    }))
}

/// Moves the cursor and clears the failures, for the holder alone.
const DELIVERED: &str = "UPDATE blok_stream_sources
    SET cursor_json = COALESCE($3, cursor_json), delivered = delivered + $4,
        attempts = 0, last_error_json = NULL, updated_at_ms = $5
    WHERE stream = $1 AND owner = $2";

/// Stores `messages` in the stream and moves the source's cursor, in one transaction; how many
/// messages were new. `source_lost` when `owner` no longer holds the source: nothing is stored.
pub async fn deliver(
    db: &dyn SqlGateway,
    (stream, owner): (&str, &str),
    (messages, cursor): (&[SourceMessage], Option<&Value>),
    now_ms: u64,
) -> Result<u64, BlokError> {
    if messages.iter().any(|m| m.id.trim().is_empty()) {
        return Err(BlokError::invalid_input(
            "ctx.deliver: a message has no id.",
            stream,
        ));
    }
    // Postgres takes no NUL in a text; in the JSON value it is written as an escape.
    let clean = |s: &str| s.replace('\0', "");
    let rows: Vec<(String, Option<String>, Option<&str>, &Value)> = messages
        .iter()
        .map(|m| {
            let key = m.key.as_deref().map(clean);
            (clean(&m.id), key, m.order_by.as_deref(), &m.value)
        })
        .collect();
    let partitions = crate::streams_tier::partitions(db, stream).await?.max(1);
    let batch: Vec<Append<'_>> = rows
        .iter()
        .map(|(id, key, order_by, value)| Append {
            stream,
            id,
            key: key.as_deref(),
            partition: match key {
                Some(_) => None,
                None => order_by.map(|by| partition_of(by, partitions)),
            },
            value,
            now_ms,
        })
        .collect();
    let moved = vec![
        json!(stream),
        json!(owner),
        cursor.map_or(Value::Null, |c| json!(c.to_string())),
        json!(messages.len()),
        json!(int(now_ms)),
    ];
    let mut list = vec![SqlStatement {
        expect: Some(SqlExpect { rows: 1 }),
        ..statement(DELIVERED, moved)
    }];
    list.extend(batch_statements(stream, partitions, &batch, now_ms)?);
    let done = db.run(&list).await.map_err(|err| {
        if err.code == CODE_SQL_EXPECT_FAILED {
            source_lost(stream)
        } else {
            err
        }
    })?;
    crate::wake::wakeups().wake_streams();
    Ok(done.iter().skip(1).map(|r| r.rows.len() as u64).sum())
}

/// Another replica listens for the stream now.
pub fn source_lost(stream: &str) -> BlokError {
    BlokError::new(
        CODE_SOURCE_LOST,
        format!("Another replica listens for the stream \"{stream}\" now."),
        "streams",
        ErrorCategory::Conflict,
    )
}

const SETTLE: &str = "UPDATE blok_stream_sources
    SET attempts = $3, last_error_json = $4, updated_at_ms = $5, next_at_ms = $6, next_for = $7
    WHERE stream = $1 AND owner = $2";

/// Records how a call of the source ended: its `attempts`th failure in a row and the error, or 0
/// and none. `next` is when it is called again, for one that polls: the app may sleep until then.
pub async fn settle_source(
    db: &dyn SqlGateway,
    (stream, owner): (&str, &str),
    attempts: u32,
    error: Option<&BlokError>,
    next: Option<&NextCall>,
    now_ms: u64,
) -> Result<(), BlokError> {
    let error = error.map(|e| json!({ "code": e.code, "message": e.message }).to_string());
    let params = vec![
        json!(stream),
        json!(owner),
        json!(attempts),
        json!(error),
        json!(int(now_ms)),
        json!(next.map(|next| int(next.at_ms))),
        json!(next.map(|next| &next.inputs)),
    ];
    db.run(&[statement(SETTLE, params)]).await?;
    Ok(())
}

/// Forgets when to call the sources of streams outside `streams`, which nothing here calls any
/// more: an app would wake for them for ever.
pub async fn forget_other_calls(db: &dyn SqlGateway, streams: &[&str]) -> Result<(), BlokError> {
    let planned = "SELECT stream FROM blok_stream_sources WHERE next_at_ms IS NOT NULL";
    let done = db.run(&[statement(planned, Vec::new())]).await?;
    let rows = done.first().map(|r| r.rows.as_slice()).unwrap_or_default();
    let forget: Vec<SqlStatement> = rows
        .iter()
        .filter_map(|row| text(row, "stream"))
        .filter(|stream| !streams.contains(&stream.as_str()))
        .map(|stream| {
            let sql = "UPDATE blok_stream_sources SET next_at_ms = NULL WHERE stream = $1";
            statement(sql, vec![json!(stream)])
        })
        .collect();
    if !forget.is_empty() {
        db.run(&forget).await?;
    }
    Ok(())
}

const RELEASE: &str = "UPDATE blok_stream_sources SET owner = NULL, lease_until_ms = NULL
    WHERE stream = $1 AND owner = $2";

/// Lets the source go (a worker that stops), so another replica listens at once.
pub async fn release_source(
    db: &dyn SqlGateway,
    (stream, owner): (&str, &str),
) -> Result<(), BlokError> {
    let params = vec![json!(stream), json!(owner)];
    db.run(&[statement(RELEASE, params)]).await?;
    Ok(())
}

/// Counts records, not offsets: a message delivered twice takes an offset it does not use.
const UNREAD: &str = "SELECT COUNT(*) AS n FROM (
    SELECT r.record_offset FROM blok_stream_offsets o
    JOIN blok_stream_records r
        ON r.stream = o.stream AND r.part = o.part AND r.record_offset >= o.next_offset
    WHERE o.stream = $1 AND o.grp = $2 LIMIT $3) unread";

/// Whether some group of `groups` has `max` records or more still to run.
pub async fn behind_by(
    db: &dyn SqlGateway,
    stream: &str,
    groups: &[String],
    max: u64,
) -> Result<bool, BlokError> {
    for group in groups {
        let params = vec![json!(stream), json!(group), json!(int(max))];
        let done = db.run(&[statement(UNREAD, params)]).await?;
        let unread = first_row(&done, 0).and_then(|row| cell(row, "n"));
        if unread.is_some_and(|n| n >= int(max)) {
            return Ok(true);
        }
    }
    Ok(false)
}

const READ_BY_GROUP: &str = "SELECT part, next_offset FROM blok_stream_offsets
    WHERE stream = $1 AND grp = $2";

const DELETE_READ: &str = "DELETE FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND record_offset < $3 AND appended_at_ms < $4";

/// Deletes records older than `before_ms` that every group of `groups` has run; how many. What a
/// source's stream keeps when its triggers set no retention.
pub async fn sweep_read(
    db: &dyn SqlGateway,
    stream: &str,
    groups: &[String],
    before_ms: u64,
) -> Result<u64, BlokError> {
    let mut read: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    for group in groups {
        let done = db
            .run(&[statement(READ_BY_GROUP, vec![json!(stream), json!(group)])])
            .await?;
        for row in done.first().map(|r| r.rows.as_slice()).unwrap_or_default() {
            let next = u64_cell(row, "next_offset");
            read.entry(u32_cell(row, "part"))
                .and_modify(|n| *n = (*n).min(next))
                .or_insert(next);
        }
    }
    let list: Vec<SqlStatement> = read
        .into_iter()
        .map(|(part, next)| {
            let cut = json!(int(before_ms));
            let params = vec![json!(stream), json!(part), json!(int(next)), cut];
            statement(DELETE_READ, params)
        })
        .collect();
    if list.is_empty() {
        return Ok(0);
    }
    let done = db.run(&list).await?;
    Ok(done.iter().map(|r| r.rows_affected).sum())
}

/// A stream's source, as `blokctl stream ls` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceState {
    pub node: String,
    pub cursor: Option<Value>,
    /// Messages stored since the source was declared, repeated ones counted.
    pub delivered: u64,
    pub owner: Option<String>,
    pub lease_until_ms: Option<u64>,
    pub attempts: u32,
    pub last_error: Option<Value>,
    /// When a source that polls is called again.
    pub next_at_ms: Option<u64>,
}

/// Every declared source, by stream.
pub async fn list_sources(
    db: &dyn SqlGateway,
) -> Result<std::collections::BTreeMap<String, SourceState>, BlokError> {
    let sql = "SELECT * FROM blok_stream_sources ORDER BY stream";
    let done = db.run(&[statement(sql, Vec::new())]).await?;
    let rows = done.first().map(|r| r.rows.as_slice()).unwrap_or_default();
    let parsed = |raw: Option<String>| raw.and_then(|t| serde_json::from_str(&t).ok());
    Ok(rows
        .iter()
        .map(|row| {
            let state = SourceState {
                node: text(row, "node").unwrap_or_default(),
                cursor: parsed(text(row, "cursor_json")),
                delivered: u64_cell(row, "delivered"),
                owner: text(row, "owner"),
                lease_until_ms: cell(row, "lease_until_ms").and_then(|n| u64::try_from(n).ok()),
                attempts: u32_cell(row, "attempts"),
                last_error: parsed(text(row, "last_error_json")),
                next_at_ms: cell(row, "next_at_ms").and_then(|n| u64::try_from(n).ok()),
            };
            (text(row, "stream").unwrap_or_default(), state)
        })
        .collect())
}
