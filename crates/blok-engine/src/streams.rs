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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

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

/// Takes the partition's next `$3` offsets, and its head's lock until the append commits.
const TAKE: &str = "UPDATE blok_stream_heads SET next_offset = next_offset + $3
    WHERE stream = $1 AND part = $2";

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

/// Creates the stream when it is new and answers how many partitions it has.
async fn ensure(db: &dyn SqlGateway, stream: &str, now_ms: u64) -> Result<u32, BlokError> {
    let list = vec![
        statement(ENSURE_STREAM, vec![json!(stream), json!(int(now_ms))]),
        statement(PARTITIONS, vec![json!(stream)]),
    ];
    let done = db.run(&list).await?;
    Ok(first_row(&done, 1)
        .and_then(|row| cell(row, "partitions"))
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1)
        .max(1))
}

/// The partition an append goes to: the one it names, else its key's, else its id's.
fn pick_partition(a: &Append<'_>, partitions: u32, node: &str) -> Result<u32, BlokError> {
    match (a.partition, a.key) {
        (Some(p), _) if p < partitions => Ok(p),
        (Some(p), _) => {
            let why = format!(
                "Stream \"{}\" has {partitions} partition(s); {p} is not one.",
                a.stream
            );
            Err(BlokError::invalid_input(why, node))
        }
        (None, Some(key)) => Ok(partition_of(key, partitions)),
        (None, None) => Ok(partition_of(a.id, partitions)),
    }
}

/// Appends one record (see [`Append`]); an id already in the stream appends nothing and answers
/// where that record is.
pub async fn append(db: &dyn SqlGateway, a: &Append<'_>) -> Result<Appended, BlokError> {
    let partitions = ensure(db, a.stream, a.now_ms).await?;
    let part = pick_partition(a, partitions, "stream/append@1")?;
    let list = vec![
        statement(HEAD, vec![json!(a.stream), json!(part)]),
        statement(TAKE, vec![json!(a.stream), json!(part), json!(1)]),
        insert_rows(a.stream, part, &[a], a.now_ms),
    ];
    let done = db.run(&list).await?;
    if let Some(row) = first_row(&done, 2) {
        return Ok(Appended {
            partition: part,
            offset: u64_cell(row, "record_offset"),
            appended: true,
        });
    }
    let there = statement(APPENDED, vec![json!(a.stream), json!(a.id)]);
    let done = db.run(&[there]).await?;
    let row = first_row(&done, 0).ok_or_else(|| {
        BlokError::unexpected("The appended record was not found.", "stream/append@1")
    })?;
    Ok(Appended {
        partition: u32_cell(row, "part"),
        offset: u64_cell(row, "record_offset"),
        appended: false,
    })
}

/// Records per INSERT of a batch, 4 parameters each: SQLite looks each parameter up by name, so a
/// statement of thousands of them costs more than several smaller ones.
const BATCH_ROWS: usize = 500;

/// Appends a batch to one stream in one transaction (one commit, so one fsync, for all of them)
/// and answers how many records it wrote. Each partition's records keep the batch's order; an id
/// already in the stream, or twice in the batch, is appended once.
pub async fn append_batch(
    db: &dyn SqlGateway,
    stream: &str,
    batch: &[Append<'_>],
    now_ms: u64,
) -> Result<u64, BlokError> {
    let partitions = ensure(db, stream, now_ms).await?;
    let list = batch_statements(stream, partitions, batch, now_ms)?;
    // Only the INSERTs answer rows: one per record written.
    let done = db.run(&list).await?;
    Ok(done.iter().map(|r| r.rows.len() as u64).sum())
}

/// The statements that append `batch`, to run as one list (one transaction).
pub(crate) fn batch_statements(
    stream: &str,
    partitions: u32,
    batch: &[Append<'_>],
    now_ms: u64,
) -> Result<Vec<SqlStatement>, BlokError> {
    let mut seen = BTreeSet::new();
    // In partition order, so two batches lock the heads they share in the same order.
    let mut by_part: BTreeMap<u32, Vec<&Append<'_>>> = BTreeMap::new();
    for a in batch {
        let part = pick_partition(a, partitions, "stream/append-batch@1")?;
        if seen.insert(a.id) {
            by_part.entry(part).or_default().push(a);
        }
    }
    let mut list = Vec::new();
    for (part, records) in &by_part {
        list.push(statement(HEAD, vec![json!(stream), json!(part)]));
        for rows in records.chunks(BATCH_ROWS) {
            let take = vec![json!(stream), json!(part), json!(rows.len())];
            list.push(statement(TAKE, take));
            list.push(insert_rows(stream, *part, rows, now_ms));
        }
    }
    Ok(list)
}

/// One INSERT of `rows` at the offsets the [`TAKE`] before it took, answering the offset of each
/// record written. An id already in the stream is left out and its offset stays unused, as after
/// retention. The unique index finds it (`ON CONFLICT`), never a query: on a stream newer than
/// the table's statistics, Postgres answers `stream = .. AND record_id = ..` from an index on the
/// stream alone and reads all of it for each record.
fn insert_rows(stream: &str, part: u32, rows: &[&Append<'_>], now_ms: u64) -> SqlStatement {
    let mut params = vec![json!(stream), json!(part), json!(int(now_ms))];
    let mut values = String::new();
    for (n, a) in rows.iter().enumerate() {
        let value = a.value.to_string();
        let p = params.len();
        let comma = if n == 0 { "" } else { ", " };
        let back = rows.len() - n;
        let (id, key, json, size) = (p + 1, p + 2, p + 3, p + 4);
        let _ = write!(values, "{comma}({back}, ${id}, ${key}, ${json}, ${size})");
        params.push(json!(a.id));
        params.push(a.key.map_or(Value::Null, |k| json!(k)));
        params.push(json!(value));
        params.push(json!(value.len()));
    }
    let sql = format!(
        "INSERT INTO blok_stream_records
    (stream, part, record_offset, record_id, record_key, value_json, size_bytes, appended_at_ms)
    SELECT h.stream, h.part, h.next_offset - v.column1, v.column2, CAST(v.column3 AS TEXT),
           v.column4, v.column5, $3
    FROM (VALUES {values}) AS v CROSS JOIN blok_stream_heads h
    WHERE h.stream = $1 AND h.part = $2
    ON CONFLICT (stream, record_id) DO NOTHING RETURNING record_offset"
    );
    statement(&sql, params)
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
    /// [`Held::replays`], once it is known: a group moved back since then settles nothing.
    pub replays: u32,
}

/// What a holder knows of its partition once it holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub next_offset: u64,
    /// Runs of the record at `next_offset` so far that failed, or that a worker counted at their
    /// start and did not finish.
    pub attempts: u32,
    /// How many times the group was moved back here.
    pub replays: u32,
}

const CLAIM: &str = "UPDATE blok_stream_offsets SET owner = $4, lease_until_ms = $5
    WHERE stream = $1 AND grp = $2 AND part = $3
      AND (owner IS NULL OR owner = $4 OR lease_until_ms IS NULL OR lease_until_ms <= $6)
    RETURNING next_offset, attempts, replays";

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
        replays: u32_cell(row, "replays"),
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
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4 AND replays = $7
      AND next_offset < $5";

/// Moves the group past `offset` once its run succeeded; false when the holder lost the
/// partition (its lease ran out, or `blokctl stream reset` moved the group).
pub async fn commit(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    offset: u64,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let next = offset.saturating_add(1);
    let params = holder_params(
        h,
        vec![json!(int(next)), json!(int(now_ms)), json!(h.replays)],
    );
    let done = db.run(&[statement(COMMIT, params)]).await?;
    Ok(done.first().is_some_and(|r| r.rows_affected > 0))
}

const STARTED: &str = "UPDATE blok_stream_offsets SET attempts = $5, updated_at_ms = $6
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4 AND replays = $7";

/// Counts an attempt of the record at the group's offset before it runs, so one that kills the
/// process counts too (BLOK-252); false when the holder lost the partition.
pub async fn record_start(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    attempts: u32,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let params = holder_params(
        h,
        vec![json!(attempts), json!(int(now_ms)), json!(h.replays)],
    );
    let done = db.run(&[statement(STARTED, params)]).await?;
    Ok(done.first().is_some_and(|r| r.rows_affected > 0))
}

const FAILED: &str = "UPDATE blok_stream_offsets
    SET attempts = $7, last_error_json = $5, updated_at_ms = $6
    WHERE stream = $1 AND grp = $2 AND part = $3 AND owner = $4 AND replays = $8";

/// Records the failed `attempts`th run of the record at the group's offset, which stays where it
/// is.
pub async fn record_failure(
    db: &dyn SqlGateway,
    h: &Holder<'_>,
    attempts: u32,
    error: &Value,
    now_ms: u64,
) -> Result<bool, BlokError> {
    let failure = vec![
        json!(error.to_string()),
        json!(int(now_ms)),
        json!(attempts),
        json!(h.replays),
    ];
    let params = holder_params(h, failure);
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
