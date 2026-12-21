//! One segment: an append-only `.log` of framed records and its sparse `.index`.
//!
//! A frame is `len: u32 LE`, `crc: u32 LE` (CRC-32 of the payload), then the payload:
//! `offset: u64`, `appended_at_ms: u64`, `id_len: u32`, `key_len: u32` (`u32::MAX`: no key), the
//! id, the key, and the value's JSON for the rest. The index holds `(offset: u64, position: u64)`
//! for the first record and then one record every [`super::SegmentConfig::index_every`] bytes;
//! it is derived from the log, so it is never fsynced and is rebuilt when it disagrees.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use blok_engine::streams::StreamRecord;
use serde_json::Value;

/// Header bytes of a frame.
pub(super) const HEADER: u64 = 8;
const FIXED: usize = 24;
/// The largest payload a frame may claim (a record's value is at most 1 MiB; ids and keys are
/// short): a longer length is a torn or corrupt header.
const MAX_PAYLOAD: u32 = 8 * 1024 * 1024;
const NO_KEY: u32 = u32::MAX;

/// A segment as the store knows it.
#[derive(Debug, Clone)]
pub(super) struct Segment {
    pub log: PathBuf,
    pub first: Option<u64>,
    /// One past the newest offset in it.
    pub next: u64,
    pub first_ms: u64,
    pub last_ms: u64,
    /// Valid bytes of the log: reads never go past them.
    pub bytes: u64,
    pub index: Vec<(u64, u64)>,
    /// Bytes since the last index entry.
    pub since_index: u64,
}

/// What [`Segment::note`] changes, to undo a batch whose write failed.
#[derive(Debug, Clone, Copy)]
pub(super) struct Mark {
    first: Option<u64>,
    next: u64,
    first_ms: u64,
    last_ms: u64,
    bytes: u64,
    entries: usize,
    since_index: u64,
}

impl Segment {
    pub fn mark(&self) -> Mark {
        Mark {
            first: self.first,
            next: self.next,
            first_ms: self.first_ms,
            last_ms: self.last_ms,
            bytes: self.bytes,
            entries: self.index.len(),
            since_index: self.since_index,
        }
    }

    pub fn restore(&mut self, m: Mark) {
        self.first = m.first;
        self.next = m.next;
        self.first_ms = m.first_ms;
        self.last_ms = m.last_ms;
        self.bytes = m.bytes;
        self.index.truncate(m.entries);
        self.since_index = m.since_index;
    }

    pub fn empty(dir: &Path, base: u64) -> Self {
        Self {
            log: dir.join(format!("{base:020}.log")),
            first: None,
            next: base,
            first_ms: 0,
            last_ms: 0,
            bytes: 0,
            index: Vec::new(),
            since_index: 0,
        }
    }

    pub fn index_path(&self) -> PathBuf {
        self.log.with_extension("index")
    }

    /// The position to start reading for `from`: the last index entry at or before it.
    pub fn seek_for(&self, from: u64) -> u64 {
        let at = self.index.partition_point(|(offset, _)| *offset <= from);
        at.checked_sub(1)
            .and_then(|i| self.index.get(i))
            .map_or(0, |(_, pos)| *pos)
    }

    /// Notes a frame of `len` bytes for `record` written at `pos`; answers whether it got an
    /// index entry.
    pub fn note(&mut self, record: (u64, u64), pos: u64, len: u64, every: u64) -> bool {
        let (offset, at_ms) = record;
        let indexed = self.index.is_empty() || self.since_index >= every;
        if indexed {
            self.index.push((offset, pos));
            self.since_index = 0;
        }
        if self.first.is_none() {
            self.first = Some(offset);
            self.first_ms = at_ms;
        }
        self.next = offset.saturating_add(1);
        self.last_ms = at_ms;
        self.bytes = pos + len;
        self.since_index += len;
        indexed
    }
}

pub(super) fn io(error: &std::io::Error, what: &str, path: &Path) -> BlokError {
    BlokError::unexpected(
        format!(
            "Stream segment {what} failed on {}: {error}",
            path.display()
        ),
        "streams",
    )
}

/// The frame of one record.
pub(super) fn encode(record: &StreamRecord) -> Vec<u8> {
    let value = record.value.to_string();
    let key = record.key.as_deref().unwrap_or("");
    let key_len = record
        .key
        .as_ref()
        .map_or(NO_KEY, |k| u32::try_from(k.len()).unwrap_or(0));
    let mut payload = Vec::with_capacity(FIXED + record.id.len() + key.len() + value.len());
    payload.extend_from_slice(&record.offset.to_le_bytes());
    payload.extend_from_slice(&record.appended_at_ms.to_le_bytes());
    payload.extend_from_slice(&u32::try_from(record.id.len()).unwrap_or(0).to_le_bytes());
    payload.extend_from_slice(&key_len.to_le_bytes());
    payload.extend_from_slice(record.id.as_bytes());
    payload.extend_from_slice(key.as_bytes());
    payload.extend_from_slice(value.as_bytes());
    let mut frame = Vec::with_capacity(payload.len() + 8);
    frame.extend_from_slice(&u32::try_from(payload.len()).unwrap_or(0).to_le_bytes());
    frame.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    frame.extend_from_slice(&payload);
    frame
}

fn le_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let raw: [u8; 8] = bytes.get(at..at + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(raw))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw))
}

/// `(offset, appended_at_ms)` of a payload, without decoding the rest.
fn stamp(payload: &[u8]) -> Option<(u64, u64)> {
    Some((le_u64(payload, 0)?, le_u64(payload, 8)?))
}

/// The record of a payload.
pub(super) fn decode(stream: &str, partition: u32, payload: &[u8]) -> Option<StreamRecord> {
    let (offset, appended_at_ms) = stamp(payload)?;
    let id_len = usize::try_from(le_u32(payload, 16)?).ok()?;
    let key_len = le_u32(payload, 20)?;
    let key_bytes = if key_len == NO_KEY {
        0
    } else {
        usize::try_from(key_len).ok()?
    };
    let id_end = FIXED.checked_add(id_len)?;
    let key_end = id_end.checked_add(key_bytes)?;
    let id = std::str::from_utf8(payload.get(FIXED..id_end)?).ok()?;
    let key = std::str::from_utf8(payload.get(id_end..key_end)?).ok()?;
    let value: Value = serde_json::from_slice(payload.get(key_end..)?).ok()?;
    Some(StreamRecord {
        stream: stream.to_owned(),
        partition,
        offset,
        id: id.to_owned(),
        key: (key_len != NO_KEY).then(|| key.to_owned()),
        value,
        appended_at_ms,
    })
}

/// Reads the next frame's payload; `None` at the end of the valid bytes or at a frame that is
/// torn, too long or fails its CRC.
pub(super) fn next_frame<R: Read>(reader: &mut R, left: u64) -> Option<Vec<u8>> {
    if left < HEADER {
        return None;
    }
    let mut header = [0_u8; 8];
    reader.read_exact(&mut header).ok()?;
    let len = le_u32(&header, 0)?;
    let crc = le_u32(&header, 4)?;
    if len > MAX_PAYLOAD || u64::from(len) > left - HEADER {
        return None;
    }
    let mut payload = vec![0_u8; usize::try_from(len).ok()?];
    reader.read_exact(&mut payload).ok()?;
    (crc32fast::hash(&payload) == crc).then_some(payload)
}

/// Opens a segment's log, checks every frame from the last index entry that still holds, and
/// cuts the log after the last frame whose CRC holds (unless `read_only`). The index is
/// rewritten when it changed.
pub(super) fn recover(
    log: &Path,
    base: u64,
    every: u64,
    read_only: bool,
) -> Result<Segment, BlokError> {
    let dir = log.parent().unwrap_or(Path::new("."));
    let mut seg = Segment::empty(dir, base);
    seg.log = log.to_path_buf();
    let len = std::fs::metadata(log)
        .map_err(|e| io(&e, "stat", log))?
        .len();
    let mut file = File::open(log).map_err(|e| io(&e, "open", log))?;
    // The first record gives the segment's first offset and time.
    if let Some(first) = next_frame(&mut file, len).as_deref().and_then(stamp) {
        seg.first = Some(first.0);
        seg.first_ms = first.1;
    }
    let stored = read_index(&seg.index_path(), len);
    let (start, kept) = resume_point(&mut file, &stored, len);
    seg.index = stored.get(..kept).map(<[_]>::to_vec).unwrap_or_default();
    let index_changed = scan(&mut seg, &mut file, (start, len), every)?;
    if seg.bytes < len && !read_only {
        let cut = OpenOptions::new()
            .write(true)
            .open(log)
            .map_err(|e| io(&e, "open", log))?;
        cut.set_len(seg.bytes)
            .map_err(|e| io(&e, "truncate", log))?;
        cut.sync_all().map_err(|e| io(&e, "fsync", log))?;
        eprintln!(
            "[blok-streams] {} cut from {len} to {} bytes after its last valid record",
            log.display(),
            seg.bytes
        );
    }
    if (index_changed || kept < stored.len()) && !read_only {
        write_index(&seg)?;
    }
    Ok(seg)
}

/// Where to scan from: the last stored index entry whose record still reads back with its
/// offset, and how many entries stay.
fn resume_point(file: &mut File, stored: &[(u64, u64)], len: u64) -> (u64, usize) {
    for kept in (1..=stored.len()).rev() {
        let Some(&(offset, pos)) = stored.get(kept - 1) else {
            continue;
        };
        if file.seek(SeekFrom::Start(pos)).is_err() {
            continue;
        }
        let ok = next_frame(file, len - pos)
            .as_deref()
            .and_then(stamp)
            .is_some_and(|(o, _)| o == offset);
        if ok {
            return (pos, kept - 1);
        }
    }
    (0, 0)
}

/// Reads frames from `start` to the end, noting each; stops at the first bad one. Answers
/// whether it added index entries.
fn scan(
    seg: &mut Segment,
    file: &mut File,
    (start, len): (u64, u64),
    every: u64,
) -> Result<bool, BlokError> {
    file.seek(SeekFrom::Start(start))
        .map_err(|e| io(&e, "seek", &seg.log))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut pos = start;
    seg.bytes = start;
    let mut added = false;
    // Entries before `start` were kept, so bytes since the last one restart from there.
    seg.since_index = 0;
    seg.index
        .truncate(seg.index.partition_point(|(_, p)| *p < start));
    while let Some(payload) = next_frame(&mut reader, len - pos) {
        let Some(stamped) = stamp(&payload) else {
            break;
        };
        if seg.first.is_some() && pos > 0 && stamped.0 < seg.next {
            break;
        }
        let frame = HEADER + payload.len() as u64;
        added |= seg.note(stamped, pos, frame, every);
        pos += frame;
    }
    Ok(added)
}

fn read_index(path: &Path, log_len: u64) -> Vec<(u64, u64)> {
    let Ok(raw) = std::fs::read(path) else {
        return Vec::new();
    };
    let mut entries: Vec<(u64, u64)> = Vec::with_capacity(raw.len() / 16);
    for chunk in raw.as_chunks::<16>().0 {
        let (Some(offset), Some(pos)) = (le_u64(chunk, 0), le_u64(chunk, 8)) else {
            break;
        };
        let increasing = entries.last().is_none_or(|&(o, p)| offset > o && pos > p);
        if pos >= log_len || !increasing {
            break;
        }
        entries.push((offset, pos));
    }
    entries
}

/// Rewrites the whole index of a segment.
pub(super) fn write_index(seg: &Segment) -> Result<(), BlokError> {
    let mut raw = Vec::with_capacity(seg.index.len() * 16);
    for (offset, pos) in &seg.index {
        raw.extend_from_slice(&offset.to_le_bytes());
        raw.extend_from_slice(&pos.to_le_bytes());
    }
    let path = seg.index_path();
    std::fs::write(&path, raw).map_err(|e| io(&e, "index write", &path))
}

/// Appends index entries to a segment's index file.
pub(super) fn append_index(seg: &Segment, entries: &[(u64, u64)]) -> Result<(), BlokError> {
    if entries.is_empty() {
        return Ok(());
    }
    let path = seg.index_path();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| io(&e, "index open", &path))?;
    let mut raw = Vec::with_capacity(entries.len() * 16);
    for (offset, pos) in entries {
        raw.extend_from_slice(&offset.to_le_bytes());
        raw.extend_from_slice(&pos.to_le_bytes());
    }
    file.write_all(&raw)
        .map_err(|e| io(&e, "index write", &path))
}

/// The offset of the segment's first record appended at or after `at_ms`.
pub(super) fn first_at(seg: &Segment, at_ms: u64) -> Result<Option<u64>, BlokError> {
    let file = File::open(&seg.log).map_err(|e| io(&e, "open", &seg.log))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut pos = 0;
    while let Some(payload) = next_frame(&mut reader, seg.bytes.saturating_sub(pos)) {
        pos += HEADER + payload.len() as u64;
        if let Some((offset, appended)) = stamp(&payload)
            && appended >= at_ms
        {
            return Ok(Some(offset));
        }
    }
    Ok(None)
}
