//! Moving a consumer group, planned before it is done: where each partition goes and how many records
//! that runs again or skips, over the database and the segment tier (BLOK-439).

use blok_domain::{BlokError, ErrorCategory};
use serde::Serialize;
use serde_json::json;

use crate::ports::SqlGateway;
use crate::stdlib_db::{cell, first_row, statement};
use crate::streams::{int, u32_cell, u64_cell};
use crate::streams_admin::{StreamReset, StreamState, list, reset};
use crate::streams_tier::{SegmentTier, TierStats};

/// What a move does to a group in one partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMove {
    pub partition: u32,
    pub from: u64,
    pub to: u64,
    /// Kept records the group has passed and will run again.
    pub again: u64,
    /// Kept records the group has not run and will not.
    pub skips: u64,
}

/// A group's row in one partition, with what a move may go to.
struct Place {
    partition: u32,
    next: u64,
    head: u64,
    /// The oldest record the database keeps.
    oldest: Option<u64>,
    tier: Option<TierStats>,
}

const PLACES: &str = "SELECT o.part, o.next_offset, COALESCE(h.next_offset, 0) AS head,
        (SELECT MIN(r.record_offset) FROM blok_stream_records r
         WHERE r.stream = o.stream AND r.part = o.part) AS oldest
    FROM blok_stream_offsets o
    LEFT JOIN blok_stream_heads h ON h.stream = o.stream AND h.part = o.part
    WHERE o.stream = $1 AND o.grp = $2 AND ($3 < 0 OR o.part = $3) ORDER BY o.part";

const FIRST_AT: &str = "SELECT MIN(record_offset) AS found FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND appended_at_ms >= $3";

const COUNT: &str = "SELECT COUNT(*) AS records FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND record_offset >= $3 AND record_offset < $4";

/// What moving `group` of `stream` (in one partition, or all) would do; nothing is written. Empty
/// when the group has no offset there yet.
pub async fn plan_move(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
    (stream, group): (&str, &str),
    to: StreamReset,
    partition: Option<u32>,
) -> Result<Vec<GroupMove>, BlokError> {
    let mut moves = Vec::new();
    for place in places(db, tier, (stream, group), partition).await? {
        let to = target(db, tier, stream, &place, to).await?;
        let (low, high) = (place.next.min(to), place.next.max(to));
        let between = count(db, stream, &place, (low, high)).await?;
        let back = to < place.next;
        moves.push(GroupMove {
            partition: place.partition,
            from: place.next,
            to,
            again: if back { between } else { 0 },
            skips: if back { 0 } else { between },
        });
    }
    Ok(moves)
}

/// Does what [`plan_move`] said, to the offset.
pub async fn apply_move(
    db: &dyn SqlGateway,
    (stream, group): (&str, &str),
    moves: &[GroupMove],
    now_ms: u64,
) -> Result<(), BlokError> {
    for m in moves {
        let to = StreamReset::Offset(m.to);
        reset(db, (stream, group), to, Some(m.partition), now_ms).await?;
    }
    Ok(())
}

/// [`list`], with the records of the segment tier in each group's lag.
pub async fn list_spanning(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
) -> Result<Vec<StreamState>, BlokError> {
    let mut streams = list(db).await?;
    let Some(tier) = tier else {
        return Ok(streams);
    };
    for stream in &mut streams {
        for group in &mut stream.groups {
            let held = tier.stats(&stream.name, group.partition)?;
            group.lag += in_tier(&held, (group.next_offset, held.next_offset));
        }
    }
    Ok(streams)
}

async fn places(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
    (stream, group): (&str, &str),
    partition: Option<u32>,
) -> Result<Vec<Place>, BlokError> {
    let part = partition.map_or(-1, i64::from);
    let params = vec![json!(stream), json!(group), json!(part)];
    let done = db.run(&[statement(PLACES, params)]).await?;
    let rows = done.first().map(|r| r.rows.as_slice()).unwrap_or_default();
    rows.iter()
        .map(|row| {
            let partition = u32_cell(row, "part");
            Ok(Place {
                partition,
                next: u64_cell(row, "next_offset"),
                head: u64_cell(row, "head"),
                oldest: cell(row, "oldest").and_then(|n| u64::try_from(n).ok()),
                tier: tier.map(|t| t.stats(stream, partition)).transpose()?,
            })
        })
        .collect()
}

/// The offset `to` is in this partition.
async fn target(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
    stream: &str,
    place: &Place,
    to: StreamReset,
) -> Result<u64, BlokError> {
    match to {
        StreamReset::Latest => Ok(place.head),
        StreamReset::Earliest => {
            let tiered = place.tier.as_ref().and_then(|t| t.first_offset);
            Ok(tiered.or(place.oldest).unwrap_or(place.head))
        }
        StreamReset::Offset(n) if n <= place.head => Ok(n),
        StreamReset::Offset(n) => Err(past_the_end(stream, place, n)),
        StreamReset::Time(at) => {
            if let Some(tier) = tier
                && let Some(found) = tier.offset_at_time(stream, place.partition, at)?
            {
                return Ok(found);
            }
            let params = vec![json!(stream), json!(place.partition), json!(int(at))];
            let done = db.run(&[statement(FIRST_AT, params)]).await?;
            let found = first_row(&done, 0).and_then(|row| cell(row, "found"));
            Ok(found
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(place.head))
        }
    }
}

/// A group put past the end would skip, in silence, records nobody appended yet.
fn past_the_end(stream: &str, place: &Place, offset: u64) -> BlokError {
    let (part, head) = (place.partition, place.head);
    BlokError::new(
        "offset_past_the_end",
        format!(
            "Partition {part} of stream \"{stream}\" ends at offset {head}; {offset} is past it."
        ),
        "streams",
        ErrorCategory::Validation,
    )
}

/// Records kept in `[low, high)` of the partition, each counted once.
async fn count(
    db: &dyn SqlGateway,
    stream: &str,
    place: &Place,
    (low, high): (u64, u64),
) -> Result<u64, BlokError> {
    let tiered = place.tier.as_ref().map_or(0, |t| in_tier(t, (low, high)));
    // Below it the database may still hold copies of what the tier took.
    let start = low.max(place.tier.as_ref().map_or(0, |t| t.next_offset));
    if start >= high {
        return Ok(tiered);
    }
    let params = vec![
        json!(stream),
        json!(place.partition),
        json!(int(start)),
        json!(int(high)),
    ];
    let done = db.run(&[statement(COUNT, params)]).await?;
    Ok(tiered + first_row(&done, 0).map_or(0, |row| u64_cell(row, "records")))
}

/// How many offsets of `[low, high)` the tier holds: its records, or a few more when some offset in
/// between was never used.
fn in_tier(held: &TierStats, (low, high): (u64, u64)) -> u64 {
    let Some(first) = held.first_offset else {
        return 0;
    };
    high.min(held.next_offset).saturating_sub(low.max(first))
}
