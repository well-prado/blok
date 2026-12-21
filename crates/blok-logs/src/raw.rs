//! The raw log of a team: NDJSON segment files, appended and `fsync`ed before an ingest is
//! acknowledged, and the cursor the indexer has committed up to.
//!
//! A segment is `raw/<first seq, 20 digits>.ndjson`; each line is a [`Record`]. The newest segment
//! is the active one; a segment the cursor has moved past is deleted.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::line::LogLine;

/// One line of a segment: the line and the sequence number ingest gave it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub seq: u64,
    /// When it was ingested (ns); picks the day index it goes to.
    pub at: i64,
    pub line: LogLine,
}

/// Where the indexer has committed up to: a byte offset in a segment, plus the next sequence
/// number to hand out (kept so it survives the deletion of every segment).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cursor {
    pub segment: u64,
    pub offset: u64,
    pub next_seq: u64,
}

#[derive(Debug)]
struct Active {
    first_seq: u64,
    file: File,
    len: u64,
}

/// The appending side of a team's raw log.
#[derive(Debug)]
pub(crate) struct RawLog {
    dir: PathBuf,
    segment_bytes: u64,
    active: Option<Active>,
    next_seq: u64,
}

pub(crate) fn segment_path(dir: &Path, first_seq: u64) -> PathBuf {
    dir.join(format!("{first_seq:020}.ndjson"))
}

/// The segments of a raw log directory, by first sequence number.
pub(crate) fn segments(dir: &Path) -> Result<Vec<u64>, Error> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if let Some(seq) = name
            .strip_suffix(".ndjson")
            .and_then(|s| s.parse::<u64>().ok())
        {
            found.push(seq);
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// `fsync`s a directory, so a file created or renamed in it survives a crash.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), Error> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

impl RawLog {
    /// Opens the raw log, cutting a torn last line (one never acknowledged) off the active segment.
    pub fn open(dir: &Path, segment_bytes: u64, cursor: Cursor) -> Result<Self, Error> {
        fs::create_dir_all(dir)?;
        let mut log = RawLog {
            dir: dir.to_path_buf(),
            segment_bytes: segment_bytes.max(1),
            active: None,
            next_seq: cursor.next_seq,
        };
        let Some(&last) = segments(dir)?.last() else {
            return Ok(log);
        };
        let path = segment_path(dir, last);
        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if whole < bytes.len() {
            file.set_len(whole as u64)?;
            file.sync_all()?;
        }
        let mut next = last;
        if let Some(record) = last_record(&bytes[..whole])? {
            next = record.seq + 1;
        }
        log.next_seq = log.next_seq.max(next);
        file.seek(SeekFrom::End(0))?;
        log.active = Some(Active {
            first_seq: last,
            file,
            len: whole as u64,
        });
        Ok(log)
    }

    /// The next sequence number ingest hands out.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// How far the raw log is durable: the active segment and its synced length.
    pub fn synced(&self) -> Option<(u64, u64)> {
        self.active.as_ref().map(|a| (a.first_seq, a.len))
    }

    /// Appends the lines as one write and `fsync`s it; returns the first and last sequence numbers.
    /// On a failed write the segment is cut back, so no part of the batch stays.
    pub fn append(&mut self, lines: &[LogLine], at: i64) -> Result<(u64, u64), Error> {
        let first = self.next_seq;
        let mut buffer = Vec::with_capacity(lines.len() * 256);
        for (i, line) in lines.iter().enumerate() {
            let record = RecordRef {
                seq: first + i as u64,
                at,
                line,
            };
            serde_json::to_writer(&mut buffer, &record)
                .map_err(|e| Error::Corrupt(e.to_string()))?;
            buffer.push(b'\n');
        }
        let active = self.active_segment()?;
        let written = active
            .file
            .write_all(&buffer)
            .and_then(|()| active.file.sync_data());
        if let Err(e) = written {
            let _ = active.file.set_len(active.len);
            let _ = active.file.seek(SeekFrom::Start(active.len));
            return Err(e.into());
        }
        active.len += buffer.len() as u64;
        self.next_seq = first + lines.len() as u64;
        Ok((first, self.next_seq.saturating_sub(1)))
    }

    fn active_segment(&mut self) -> Result<&mut Active, Error> {
        let rotate = self
            .active
            .as_ref()
            .is_none_or(|a| a.len >= self.segment_bytes);
        if rotate {
            let path = segment_path(&self.dir, self.next_seq);
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            sync_dir(&self.dir)?;
            let len = file.metadata()?.len();
            self.active = Some(Active {
                first_seq: self.next_seq,
                file,
                len,
            });
        }
        self.active
            .as_mut()
            .ok_or_else(|| Error::Corrupt("no active raw segment".into()))
    }
}

#[derive(Serialize)]
struct RecordRef<'a> {
    seq: u64,
    at: i64,
    line: &'a LogLine,
}

fn last_record(bytes: &[u8]) -> Result<Option<Record>, Error> {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let start = trimmed
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);
    serde_json::from_slice(&trimmed[start..])
        .map(Some)
        .map_err(|e| Error::Corrupt(format!("last raw record: {e}")))
}

/// Reads whole records after `cursor`, up to `synced` (the durable end of the active segment)
/// and about `max_bytes`; returns them and the cursor just past them.
pub(crate) fn read_pending(
    dir: &Path,
    cursor: Cursor,
    synced: Option<(u64, u64)>,
    max_bytes: u64,
) -> Result<(Vec<Record>, Cursor), Error> {
    let mut records = Vec::new();
    let mut at = cursor;
    let mut budget = max_bytes;
    for first in segments(dir)?.into_iter().filter(|s| *s >= cursor.segment) {
        if first > at.segment {
            at = Cursor {
                segment: first,
                offset: 0,
                ..at
            };
        }
        let end = match synced {
            Some((active, len)) if active == first => len,
            _ => fs::metadata(segment_path(dir, first))?.len(),
        };
        let consumed = read_segment(
            dir,
            first,
            at.offset,
            end.min(at.offset + budget),
            &mut records,
        )?;
        at.offset += consumed;
        budget = budget.saturating_sub(consumed);
        let done_with_segment =
            at.offset >= end && synced.is_some_and(|(active, _)| active != first);
        if budget == 0 || !done_with_segment {
            break;
        }
    }
    if let Some(last) = records.last() {
        at.next_seq = at.next_seq.max(last.seq + 1);
    }
    Ok((records, at))
}

/// Reads the whole lines of `[from, to)` in a segment; returns how many bytes they took.
fn read_segment(
    dir: &Path,
    first: u64,
    from: u64,
    to: u64,
    out: &mut Vec<Record>,
) -> Result<u64, Error> {
    if to <= from {
        return Ok(0);
    }
    let mut file = File::open(segment_path(dir, first))?;
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    (&mut file).take(to - from).read_to_end(&mut bytes)?;
    let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    if whole == 0 {
        // A record longer than the budget: read on to the end of its line.
        return read_long_line(&mut file, bytes, out);
    }
    for raw in bytes[..whole]
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
    {
        match serde_json::from_slice::<Record>(raw) {
            Ok(record) => out.push(record),
            Err(e) => {
                tracing::error!(segment = first, error = %e, "blok-logs: skipping a corrupt raw record");
            }
        }
    }
    Ok(whole as u64)
}

fn read_long_line(
    file: &mut File,
    mut bytes: Vec<u8>,
    out: &mut Vec<Record>,
) -> Result<u64, Error> {
    let mut rest = Vec::new();
    file.read_to_end(&mut rest)?;
    let Some(end) = rest.iter().position(|b| *b == b'\n') else {
        return Ok(0);
    };
    bytes.extend_from_slice(&rest[..end]);
    if let Ok(record) = serde_json::from_slice::<Record>(&bytes) {
        out.push(record);
    }
    Ok(bytes.len() as u64 + 1)
}

/// Reads the committed cursor (the default one when the team is new).
pub(crate) fn load_cursor(path: &Path) -> Result<Cursor, Error> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("cursor: {e}")))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Cursor::default()),
        Err(e) => Err(e.into()),
    }
}

/// Writes the cursor atomically: a temporary file, `fsync`, rename, `fsync` of the directory.
pub(crate) fn store_cursor(path: &Path, cursor: Cursor) -> Result<(), Error> {
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(&cursor).map_err(|e| Error::Corrupt(e.to_string()))?;
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Deletes the segments the cursor has moved past.
pub(crate) fn drop_indexed_segments(dir: &Path, cursor: Cursor) -> Result<(), Error> {
    for first in segments(dir)?.into_iter().filter(|s| *s < cursor.segment) {
        fs::remove_file(segment_path(dir, first))?;
    }
    Ok(())
}
