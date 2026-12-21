//! The file-segment tier of streams (CLOUD-9): [`SegmentStore`] implements
//! [`blok_engine::streams_tier::SegmentTier`] on a directory of append-only segment files, one
//! folder per partition (`<dir>/<stream>/<partition>/<base offset>.log` + `.index`).
//!
//! - A segment grows to [`SegmentConfig::max_segment_bytes`], then the next record opens a new
//!   one named by its offset. Every record carries a CRC-32 of its bytes.
//! - [`FsyncPolicy`] says when appended bytes reach the disk: after every append (`always`, the
//!   default), at most every so many milliseconds, or when the OS decides (`never`).
//! - Opening a partition checks its segments from their last index entry on and cuts a log after
//!   its last record whose CRC holds, so a crash in the middle of a write loses only the torn
//!   record (which the database still holds, as the move deletes it only after the append).
//! - Retention deletes whole segments.
//! - One process writes a directory: [`SegmentStore::open`] takes an exclusive lock on
//!   `<dir>/.lock`; [`SegmentStore::open_read_only`] (for `blokctl stream`) takes none and never
//!   cuts a file.

mod file;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use blok_domain::BlokError;
use blok_engine::streams::StreamRecord;
use blok_engine::streams_tier::{SegmentTier, TierStats, TierSwept};

use file::{HEADER, Segment, decode, encode, io, next_frame};

/// When appended bytes are flushed to the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// After every append (one fsync per batch the mover writes).
    Always,
    /// At most every this many milliseconds (and when a segment is sealed).
    IntervalMs(u64),
    /// Left to the OS: a power cut may lose what the OS had not written.
    Never,
}

impl FsyncPolicy {
    /// `always`, `never`, or a duration like `100ms` / `1s`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "always" | "" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => blok_domain::parse_duration_ms(other)
                .map(Self::IntervalMs)
                .map_err(|e| {
                    format!("fsync policy \"{other}\": {e} (always, never or a duration)")
                }),
        }
    }
}

/// How segments are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentConfig {
    pub max_segment_bytes: u64,
    pub fsync: FsyncPolicy,
    /// Bytes of log between two index entries.
    pub index_every: u64,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: 64 * 1024 * 1024,
            fsync: FsyncPolicy::Always,
            index_every: 4 * 1024,
        }
    }
}

#[derive(Debug)]
struct Partition {
    dir: PathBuf,
    segments: Vec<Segment>,
    /// The newest segment's log, open for appends.
    active: Option<File>,
    synced_at: Instant,
    unsynced: bool,
}

type Key = (String, u32);

/// A directory of stream segments.
#[derive(Debug)]
pub struct SegmentStore {
    root: PathBuf,
    config: SegmentConfig,
    read_only: bool,
    parts: Mutex<HashMap<Key, Arc<Mutex<Partition>>>>,
    _lock: Option<File>,
}

impl SegmentStore {
    /// Opens (or creates) the directory for writing; fails when another process holds it.
    pub fn open(root: impl Into<PathBuf>, config: SegmentConfig) -> Result<Self, BlokError> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| io(&e, "mkdir", &root))?;
        let path = root.join(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io(&e, "lock open", &path))?;
        if lock.try_lock().is_err() {
            return Err(BlokError::unexpected(
                format!(
                    "Stream segments in {} are held by another process: one `blokctl serve --workers` writes a segment directory.",
                    root.display()
                ),
                "streams",
            ));
        }
        Ok(Self::new(root, config, false, Some(lock)))
    }

    /// Opens the directory to read only: takes no lock and cuts no file.
    pub fn open_read_only(root: impl Into<PathBuf>) -> Self {
        Self::new(root.into(), SegmentConfig::default(), true, None)
    }

    fn new(root: PathBuf, config: SegmentConfig, read_only: bool, lock: Option<File>) -> Self {
        Self {
            root,
            config,
            read_only,
            parts: Mutex::new(HashMap::new()),
            _lock: lock,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of one partition: the stream's name with every byte but `[A-Za-z0-9_-]`
    /// written as `%XX`, so no name leaves the directory.
    fn partition_dir(&self, stream: &str, partition: u32) -> PathBuf {
        let mut name = String::with_capacity(stream.len());
        for byte in stream.bytes() {
            if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                name.push(char::from(byte));
            } else {
                let _ = write!(name, "%{byte:02X}");
            }
        }
        self.root.join(name).join(partition.to_string())
    }

    fn partition(&self, stream: &str, partition: u32) -> Result<Arc<Mutex<Partition>>, BlokError> {
        let key = (stream.to_owned(), partition);
        let mut parts = guard(&self.parts)?;
        if let Some(found) = parts.get(&key) {
            return Ok(Arc::clone(found));
        }
        let dir = self.partition_dir(stream, partition);
        let loaded = Arc::new(Mutex::new(self.load(dir)?));
        parts.insert(key, Arc::clone(&loaded));
        Ok(loaded)
    }

    /// Finds and recovers a partition's segments, oldest first.
    fn load(&self, dir: PathBuf) -> Result<Partition, BlokError> {
        let mut bases: Vec<u64> = match std::fs::read_dir(&dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    name.strip_suffix(".log")?.parse().ok()
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(io(&e, "list", &dir)),
        };
        bases.sort_unstable();
        let mut segments = Vec::with_capacity(bases.len());
        for base in bases {
            let log = dir.join(format!("{base:020}.log"));
            let seg = file::recover(&log, base, self.config.index_every, self.read_only)?;
            segments.push(seg);
        }
        Ok(Partition {
            dir,
            segments,
            active: None,
            synced_at: Instant::now(),
            unsynced: false,
        })
    }

    fn with<T>(
        &self,
        stream: &str,
        partition: u32,
        f: impl FnOnce(&mut Partition) -> Result<T, BlokError>,
    ) -> Result<T, BlokError> {
        let part = self.partition(stream, partition)?;
        let mut held = guard(&part)?;
        f(&mut held)
    }
}

fn guard<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>, BlokError> {
    m.lock()
        .map_err(|_| BlokError::unexpected("A stream segment lock was poisoned.", "streams"))
}

impl Partition {
    fn next(&self) -> u64 {
        self.segments.last().map_or(0, |s| s.next)
    }

    /// The newest segment's log, opened for appends, and its segment.
    fn active(&mut self) -> Result<(&mut File, &mut Segment), BlokError> {
        let (Some(seg), active) = (self.segments.last_mut(), &mut self.active) else {
            return Err(BlokError::unexpected("No open stream segment.", "streams"));
        };
        if active.is_none() {
            std::fs::create_dir_all(&self.dir).map_err(|e| io(&e, "mkdir", &self.dir))?;
            let mut opened = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&seg.log)
                .map_err(|e| io(&e, "open", &seg.log))?;
            // Bytes past the last record known (a failed write) are cut before appending.
            opened
                .set_len(seg.bytes)
                .map_err(|e| io(&e, "truncate", &seg.log))?;
            opened
                .seek(SeekFrom::Start(seg.bytes))
                .map_err(|e| io(&e, "seek", &seg.log))?;
            *active = Some(opened);
        }
        match active.as_mut() {
            Some(file) => Ok((file, seg)),
            None => Err(BlokError::unexpected("No open stream segment.", "streams")),
        }
    }

    /// Flushes the open log to the disk when `policy` asks for it now (`sealing`: it is closed).
    fn sync(&mut self, policy: FsyncPolicy, sealing: bool) -> Result<(), BlokError> {
        let due = match policy {
            FsyncPolicy::Always => true,
            FsyncPolicy::Never => false,
            FsyncPolicy::IntervalMs(ms) => {
                sealing || self.synced_at.elapsed().as_millis() >= u128::from(ms)
            }
        };
        if !due || !self.unsynced {
            return Ok(());
        }
        if let (Some(file), Some(seg)) = (self.active.as_ref(), self.segments.last()) {
            file.sync_data().map_err(|e| io(&e, "fsync", &seg.log))?;
        }
        self.unsynced = false;
        self.synced_at = Instant::now();
        Ok(())
    }

    /// Writes one batch of frames to the newest segment and notes them; a failed write leaves
    /// the segment as it was known before, so its next offset never passes what is on disk.
    fn write(&mut self, frames: &[(u64, u64, Vec<u8>)], every: u64) -> Result<(), BlokError> {
        if frames.is_empty() {
            return Ok(());
        }
        let (file, seg) = self.active()?;
        let before = seg.mark();
        let mut buffer = Vec::with_capacity(frames.iter().map(|f| f.2.len()).sum());
        let mut entries = Vec::new();
        let mut pos = seg.bytes;
        for (offset, at_ms, frame) in frames {
            let len = frame.len() as u64;
            if seg.note((*offset, *at_ms), pos, len, every) {
                entries.push((*offset, pos));
            }
            buffer.extend_from_slice(frame);
            pos += len;
        }
        let written = file
            .write_all(&buffer)
            .map_err(|e| io(&e, "write", &seg.log))
            .and_then(|()| file::append_index(seg, &entries));
        if let Err(error) = written {
            seg.restore(before);
            // The file may hold part of the batch: reopen it at the known end next time.
            self.active = None;
            return Err(error);
        }
        self.unsynced = true;
        Ok(())
    }

    /// Closes the newest segment and opens an empty one at `base`.
    fn roll(&mut self, base: u64, policy: FsyncPolicy) -> Result<(), BlokError> {
        if self.active.is_some() {
            self.sync(policy, true)?;
        }
        self.active = None;
        self.segments.push(Segment::empty(&self.dir, base));
        Ok(())
    }

    fn append(
        &mut self,
        records: &[StreamRecord],
        config: &SegmentConfig,
    ) -> Result<u64, BlokError> {
        let mut written = 0;
        let mut batch: Vec<(u64, u64, Vec<u8>)> = Vec::new();
        let mut batch_bytes = 0;
        let mut next = self.next();
        for record in records {
            if record.offset < next {
                continue;
            }
            let frame = encode(record);
            let len = frame.len() as u64;
            let size = self.segments.last().map_or(0, |s| s.bytes) + batch_bytes;
            let full = self
                .segments
                .last()
                .is_none_or(|s| s.first.is_some() || !batch.is_empty())
                && size + len > config.max_segment_bytes;
            if self.segments.is_empty() || full {
                self.write(&batch, config.index_every)?;
                batch.clear();
                batch_bytes = 0;
                self.roll(record.offset, config.fsync)?;
            }
            batch.push((record.offset, record.appended_at_ms, frame));
            batch_bytes += len;
            next = record.offset.saturating_add(1);
            written += 1;
        }
        self.write(&batch, config.index_every)?;
        self.sync(config.fsync, false)?;
        Ok(written)
    }

    fn read(
        &self,
        (stream, partition): (&str, u32),
        from: u64,
        limit: usize,
    ) -> Result<Vec<StreamRecord>, BlokError> {
        let mut found = Vec::new();
        let start = self.segments.partition_point(|s| s.next <= from);
        for seg in self.segments.iter().skip(start) {
            if found.len() >= limit {
                break;
            }
            read_segment(
                seg,
                (stream, partition),
                from,
                limit - found.len(),
                &mut found,
            )?;
        }
        Ok(found)
    }

    fn retain(
        &mut self,
        cutoff: Option<u64>,
        max_bytes: Option<u64>,
    ) -> Result<TierSwept, BlokError> {
        let mut swept = TierSwept::default();
        let mut total: u64 = self.segments.iter().map(|s| s.bytes).sum();
        while let Some(oldest) = self.segments.first() {
            let aged = cutoff.is_some_and(|c| oldest.first.is_some() && oldest.last_ms < c);
            let over = max_bytes.is_some_and(|max| total > max);
            if !aged && !over {
                break;
            }
            let gone = self.segments.remove(0);
            if self.segments.is_empty() {
                self.active = None;
            }
            for path in [gone.log.clone(), gone.index_path()] {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io(&e, "delete", &path)),
                }
            }
            total = total.saturating_sub(gone.bytes);
            swept.segments += 1;
            swept.bytes += gone.bytes;
        }
        Ok(swept)
    }
}

/// Appends to `found` up to `limit` records of one segment from `from` on.
fn read_segment(
    seg: &Segment,
    (stream, partition): (&str, u32),
    from: u64,
    limit: usize,
    found: &mut Vec<StreamRecord>,
) -> Result<(), BlokError> {
    let pos = seg.seek_for(from);
    let mut file = File::open(&seg.log).map_err(|e| io(&e, "open", &seg.log))?;
    file.seek(SeekFrom::Start(pos))
        .map_err(|e| io(&e, "seek", &seg.log))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut at = pos;
    let mut taken = 0;
    while taken < limit {
        let Some(payload) = next_frame(&mut reader, seg.bytes.saturating_sub(at)) else {
            break;
        };
        at += HEADER + payload.len() as u64;
        let Some(record) = decode(stream, partition, &payload) else {
            return Err(BlokError::unexpected(
                format!("A record in {} does not decode.", seg.log.display()),
                "streams",
            ));
        };
        if record.offset >= from {
            found.push(record);
            taken += 1;
        }
    }
    Ok(())
}

impl SegmentTier for SegmentStore {
    fn next_offset(&self, stream: &str, partition: u32) -> Result<u64, BlokError> {
        self.with(stream, partition, |p| Ok(p.next()))
    }

    fn append(&self, records: &[StreamRecord]) -> Result<u64, BlokError> {
        let Some(first) = records.first() else {
            return Ok(0);
        };
        if self.read_only {
            return Err(BlokError::unexpected(
                "Stream segments were opened to read only.",
                "streams",
            ));
        }
        let mixed = records
            .iter()
            .any(|r| r.stream != first.stream || r.partition != first.partition);
        if mixed {
            return Err(BlokError::invalid_input(
                "One append to the segment tier holds records of one partition.",
                "streams",
            ));
        }
        let config = self.config;
        self.with(&first.stream, first.partition, |p| {
            p.append(records, &config)
        })
    }

    fn read(
        &self,
        stream: &str,
        partition: u32,
        from: u64,
        limit: usize,
    ) -> Result<Vec<StreamRecord>, BlokError> {
        self.with(stream, partition, |p| {
            p.read((stream, partition), from, limit)
        })
    }

    fn retain(
        &self,
        stream: &str,
        partition: u32,
        older_than_ms: Option<u64>,
        max_bytes: Option<u64>,
    ) -> Result<TierSwept, BlokError> {
        if self.read_only {
            return Ok(TierSwept::default());
        }
        self.with(stream, partition, |p| p.retain(older_than_ms, max_bytes))
    }

    fn stats(&self, stream: &str, partition: u32) -> Result<TierStats, BlokError> {
        self.with(stream, partition, |p| {
            Ok(TierStats {
                segments: p.segments.len() as u64,
                bytes: p.segments.iter().map(|s| s.bytes).sum(),
                first_offset: p.segments.iter().find_map(|s| s.first),
                next_offset: p.next(),
            })
        })
    }

    fn offset_at_time(
        &self,
        stream: &str,
        partition: u32,
        at_ms: u64,
    ) -> Result<Option<u64>, BlokError> {
        self.with(stream, partition, |p| {
            let Some(seg) = p
                .segments
                .iter()
                .find(|s| s.first.is_some() && s.last_ms >= at_ms)
            else {
                return Ok(None);
            };
            file::first_at(seg, at_ms)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
