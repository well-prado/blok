//! Streams on the project database (CLOUD-8): append-only records in partitions, and consumer
//! groups that read each partition in order from a committed offset. Every operation is a short
//! list of portable statements (SQLite 3.35+ and Postgres 14+) run through a [`SqlGateway`]:
//! `stream/append@1` runs them through `ctx.sql` (so inside a `transaction` block an append
//! commits or rolls back with the block), the stream workers and `blokctl stream` through the
//! host store. The tables are host migration 14.
//!
//! A partition's head row hands out its offsets: an append locks it, so two appends to one
//! partition commit in offset order and a reader never sees offset 6 before offset 5. A group's
//! row per partition holds `next_offset`, the first record it has not finished, and the worker
//! that holds the partition (`owner`, until `lease_until_ms`).

use blok_domain::{BlokError, StreamStart};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::ports::{SqlGateway, SqlResult, SqlStatement};
use crate::stdlib_db::{cell, first_row, statement};

pub use crate::streams_admin::{
    GroupState, Retention, StreamReset, StreamState, list, reset, sweep, tail,
};

const REGISTER: &str = "INSERT INTO blok_streams (name, partitions, created_at_ms)
    VALUES ($1, $2, $3)
    ON CONFLICT (name) DO UPDATE SET partitions = CASE
        WHEN excluded.partitions > blok_streams.partitions THEN excluded.partitions
        ELSE blok_streams.partitions END
    RETURNING partitions";

const ENSURE_STREAM: &str = "INSERT INTO blok_streams (name, partitions, created_at_ms)
    VALUES ($1, 1, $2) ON CONFLICT (name) DO NOTHING";

const PARTITIONS: &str = "SELECT partitions FROM blok_streams WHERE name = $1";

const HEAD: &str = "INSERT INTO blok_stream_heads (stream, part, next_offset)
    VALUES ($1, $2, 0) ON CONFLICT (stream, part) DO NOTHING";

/// Takes the partition's next offset, unless a record with this id is already there.
const BUMP: &str = "UPDATE blok_stream_heads SET next_offset = next_offset + 1
    WHERE stream = $1 AND part = $2
      AND NOT EXISTS (SELECT 1 FROM blok_stream_records WHERE stream = $1 AND record_id = $3)";

const INSERT: &str = "INSERT INTO blok_stream_records
    (stream, part, record_offset, record_id, record_key, value_json, size_bytes, appended_at_ms)
    SELECT $1, $2, next_offset - 1, $3, CAST($4 AS TEXT), $5, $6, $7
    FROM blok_stream_heads
    WHERE stream = $1 AND part = $2
      AND NOT EXISTS (SELECT 1 FROM blok_stream_records WHERE stream = $1 AND record_id = $3)";

const APPENDED: &str = "SELECT part, record_offset FROM blok_stream_records
    WHERE stream = $1 AND record_id = $2";

/// One record of a stream.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamRecord {
    pub stream: String,
    pub partition: u32,
    pub offset: u64,
    pub id: String,
    pub key: Option<String>,
    pub value: Value,
    pub appended_at_ms: u64,
}

/// What to append: `partition` wins over `key`; with neither, the record's id picks one.
#[derive(Debug, Clone)]
pub struct Append<'a> {
    pub stream: &'a str,
    pub id: &'a str,
    pub key: Option<&'a str>,
    pub partition: Option<u32>,
    pub value: &'a Value,
    pub now_ms: u64,
}

/// Where an append landed; `appended` is false when a record with its id was already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    pub partition: u32,
    pub offset: u64,
    pub appended: bool,
}

/// The partition a key goes to: FNV-1a, so it is the same in every process and release.
pub fn partition_of(key: &str, partitions: u32) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    u32::try_from(hash % u64::from(partitions.max(1))).unwrap_or(0)
}

/// Appends one record (see [`Append`]); an id already in the stream appends nothing and answers
/// where that record is.
pub async fn append(db: &dyn SqlGateway, a: &Append<'_>) -> Result<Appended, BlokError> {
    let now = int(a.now_ms);
    let ensure = vec![
        statement(ENSURE_STREAM, vec![json!(a.stream), json!(now)]),
        statement(PARTITIONS, vec![json!(a.stream)]),
    ];
    let done = db.run(&ensure).await?;
    let partitions = first_row(&done, 1)
        .and_then(|row| cell(row, "partitions"))
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1)
        .max(1);
    let part = match (a.partition, a.key) {
        (Some(p), _) if p < partitions => p,
        (Some(p), _) => {
            let why = format!(
                "Stream \"{}\" has {partitions} partition(s); {p} is not one.",
                a.stream
            );
            return Err(BlokError::invalid_input(why, "stream/append@1"));
        }
        (None, Some(key)) => partition_of(key, partitions),
        (None, None) => partition_of(a.id, partitions),
    };
    let value_json = a.value.to_string();
    let size = value_json.len();
    let (stream, id, part_v) = (json!(a.stream), json!(a.id), json!(part));
    let key = a.key.map_or(Value::Null, |k| json!(k));
    let list = vec![
        statement(HEAD, vec![stream.clone(), part_v.clone()]),
        statement(BUMP, vec![stream.clone(), part_v.clone(), id.clone()]),
        statement(
            INSERT,
            vec![
                stream.clone(),
                part_v,
                id.clone(),
                key,
                json!(value_json),
                json!(size),
                json!(now),
            ],
        ),
        statement(APPENDED, vec![stream, id]),
    ];
    let done = db.run(&list).await?;
    let appended = done.get(2).is_some_and(|r| r.rows_affected > 0);
    let row = first_row(&done, 3).ok_or_else(|| {
        BlokError::unexpected("The appended record was not found.", "stream/append@1")
    })?;
    Ok(Appended {
        partition: u32_cell(row, "part"),
        offset: u64_cell(row, "record_offset"),
        appended,
    })
}

/// Declares the stream with at least `partitions` partitions (a stream only gains some) and
/// answers how many it has.
pub async fn register(
    db: &dyn SqlGateway,
    stream: &str,
    partitions: u32,
    now_ms: u64,
) -> Result<u32, BlokError> {
    let row = vec![statement(
        REGISTER,
        vec![json!(stream), json!(partitions.max(1)), json!(int(now_ms))],
    )];
    let done = db.run(&row).await?;
    let count = first_row(&done, 0)
        .and_then(|row| cell(row, "partitions"))
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1);
    let heads: Vec<SqlStatement> = (0..count)
        .map(|p| statement(HEAD, vec![json!(stream), json!(p)]))
        .collect();
    db.run(&heads).await?;
    Ok(count)
}

const JOIN_EARLIEST: &str = "INSERT INTO blok_stream_offsets
    (stream, grp, part, next_offset, attempts, updated_at_ms)
    VALUES ($1, $2, $3, 0, 0, $4)
    ON CONFLICT (stream, grp, part) DO NOTHING";

const JOIN_LATEST: &str = "INSERT INTO blok_stream_offsets
    (stream, grp, part, next_offset, attempts, updated_at_ms)
    SELECT $1, $2, $3, next_offset, 0, $4 FROM blok_stream_heads WHERE stream = $1 AND part = $3
    ON CONFLICT (stream, grp, part) DO NOTHING";

/// Gives `group` an offset in each of the stream's `partitions` it has none in yet: the first
/// record (`earliest`) or the next one appended (`latest`). An existing offset is kept.
pub async fn join_group(
    db: &dyn SqlGateway,
    (stream, group): (&str, &str),
    partitions: u32,
    from: StreamStart,
    now_ms: u64,
) -> Result<(), BlokError> {
    let sql = match from {
        StreamStart::Earliest => JOIN_EARLIEST,
        StreamStart::Latest => JOIN_LATEST,
    };
    let rows: Vec<SqlStatement> = (0..partitions)
        .map(|p| {
            let params = vec![json!(stream), json!(group), json!(p), json!(int(now_ms))];
            statement(sql, params)
        })
        .collect();
    db.run(&rows).await?;
    Ok(())
}

/// One consumer's hold on one partition of a group.
#[derive(Debug, Clone)]
pub struct Holder<'a> {
    pub stream: &'a str,
    pub group: &'a str,
    pub partition: u32,
    pub owner: &'a str,
}

/// What a holder knows of its partition once it holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub next_offset: u64,
    /// Failed runs of the record at `next_offset` so far.
    pub attempts: u32,
}

const CLAIM: &str = "UPDATE blok_stream_offsets SET owner = $4, lease_until_ms = $5
    WHERE stream = $1 AND grp = $2 AND part = $3
      AND (owner IS NULL OR owner = $4 OR lease_until_ms IS NULL OR lease_until_ms <= $6)
    RETURNING next_offset, attempts";

/// Takes (or renews) the partition for `lease_ms`, unless another holder's lease is still on.
pub async fn claim(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    lease_ms: u64,
    now_ms: u64,
) -> Result<Option<Held>, BlokError> {
    let until = now_ms.saturating_add(lease_ms);
    let params = vec![
        json!(h.stream),
        json!(h.group),
        json!(h.partition),
        json!(h.owner),
        json!(int(until)),
        json!(int(now_ms)),
    ];
    let done = db.run(&[statement(CLAIM, params)]).await?;
    Ok(first_row(&done, 0).map(|row| Held {
        next_offset: u64_cell(row, "next_offset"),
        attempts: u32_cell(row, "attempts"),
    }))
}

const FETCH: &str = "SELECT record_offset, record_id, record_key, value_json, appended_at_ms
    FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND record_offset >= $3
    ORDER BY record_offset ASC LIMIT $4";

/// Up to `limit` records of the partition from `from` on, in offset order.
pub async fn fetch(
    db: &dyn SqlGateway,
    (stream, partition): (&str, u32),
    from: u64,
    limit: u32,
) -> Result<Vec<StreamRecord>, BlokError> {
    let params = vec![
        json!(stream),
        json!(partition),
        json!(int(from)),
        json!(limit),
    ];
    let done = db.run(&[statement(FETCH, params)]).await?;
    records(stream, Some(partition), &done)
}

/// The records of a statement's rows.
pub(crate) fn records(
    stream: &str,
    partition: Option<u32>,
    done: &[SqlResult],
) -> Result<Vec<StreamRecord>, BlokError> {
    let rows = done.first().map(|r| r.rows.as_slice()).unwrap_or_default();
    rows.iter()
        .map(|row| {
            let raw = row
                .get("value_json")
                .and_then(Value::as_str)
                .unwrap_or("null");
            let value = serde_json::from_str(raw).map_err(|e| {
                BlokError::unexpected(format!("A stream record is not JSON: {e}"), "streams")
            })?;
            Ok(StreamRecord {
                stream: stream.to_owned(),
                partition: partition.unwrap_or_else(|| u32_cell(row, "part")),
                offset: u64_cell(row, "record_offset"),
                id: text(row, "record_id").unwrap_or_default(),
                key: text(row, "record_key"),
                value,
                appended_at_ms: u64_cell(row, "appended_at_ms"),
            })
        })
        .collect()
}

const COMMIT: &str = "UPDATE blok_stream_offsets
    SET next_offset = $5, attempts = 0, last_error_json = NULL, updated_at_ms = $6
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4 AND next_offset < $5";

/// Moves the group past `offset` once its run succeeded; false when the holder lost the
/// partition (its lease ran out, or `blokctl stream reset` moved the group).
pub async fn commit(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    offset: u64,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let next = offset.saturating_add(1);
    let params = holder_params(h, vec![json!(int(next)), json!(int(now_ms))]);
    let done = db.run(&[statement(COMMIT, params)]).await?;
    Ok(done.first().is_some_and(|r| r.rows_affected > 0))
}

const FAILED: &str = "UPDATE blok_stream_offsets
    SET attempts = attempts + 1, last_error_json = $5, updated_at_ms = $6
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4";

/// Counts a failed run of the record at the group's offset, which stays where it is.
pub async fn record_failure(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    error: &Value,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let params = holder_params(h, vec![json!(error.to_string()), json!(int(now_ms))]);
    let done = db.run(&[statement(FAILED, params)]).await?;
    Ok(done.first().is_some_and(|r| r.rows_affected > 0))
}

const RELEASE: &str = "UPDATE blok_stream_offsets SET owner = NULL, lease_until_ms = NULL
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4";

/// Lets the partition go at once (a worker that stops), so another holder need not wait for
/// the lease to run out.
pub async fn release(db: &dyn SqlGateway, h: &Holder<'_>) -> Result<(), BlokError> {
    db.run(&[statement(RELEASE, holder_params(h, Vec::new()))])
        .await?;
    Ok(())
}

fn holder_params(h: &Holder<'_>, more: Vec<Value>) -> Vec<Value> {
    let mut params = vec![
        json!(h.stream),
        json!(h.group),
        json!(h.partition),
        json!(h.owner),
    ];
    params.extend(more);
    params
}

pub(crate) fn int(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

pub(crate) fn u64_cell(row: &Map<String, Value>, column: &str) -> u64 {
    cell(row, column)
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0)
}

pub(crate) fn u32_cell(row: &Map<String, Value>, column: &str) -> u32 {
    cell(row, column)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

pub(crate) fn text(row: &Map<String, Value>, column: &str) -> Option<String> {
    row.get(column)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_always_goes_to_the_same_partition() {
        assert_eq!(partition_of("order-1", 8), partition_of("order-1", 8));
        assert_eq!(partition_of("anything", 1), 0);
        assert_eq!(partition_of("anything", 0), 0);
        let spread: std::collections::BTreeSet<u32> =
            (0..64).map(|i| partition_of(&format!("k{i}"), 4)).collect();
        assert_eq!(spread.len(), 4, "keys spread over every partition");
    }
}
