//! The write-ahead log: every series and sample of the head, in framed, checksummed records.
//!
//! A frame is `len: u32 LE`, `crc32(payload): u32 LE`, then the payload: `1` + a series record
//! (`id`, label count, name/value strings) or `2` + a sample batch (count, then per sample `id`,
//! zigzag timestamp, the value's 64 bits LE). Appends collect in memory and reach the file at
//! [`Wal::flush`], which writes and `fsync`s them: what a crash can lose is what was appended since
//! the last flush. Replay stops at the first torn or corrupt frame and truncates the file there.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::bits::{ByteReader, put_str, put_uvarint, put_varint};
use crate::error::{TsdbError, corrupt};
use crate::fsutil::sync_dir;
use crate::model::Labels;

const REC_SERIES: u8 = 1;
const REC_SAMPLES: u8 = 2;

/// One record read back from the log.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WalRecord {
    Series { id: u64, labels: Labels },
    Samples(Vec<(u64, i64, f64)>),
}

/// An open log file and the records not yet flushed.
#[derive(Debug)]
pub(crate) struct Wal {
    path: PathBuf,
    file: File,
    pending: Vec<u8>,
    pending_samples: Vec<(u64, i64, f64)>,
}

impl Wal {
    /// Opens (or creates) the log, returning it with the records it holds.
    pub(crate) fn open(path: &Path) -> Result<(Self, Vec<WalRecord>), TsdbError> {
        let mut data = Vec::new();
        if path.exists() {
            File::open(path)?.read_to_end(&mut data)?;
        }
        let (records, good) = read_records(&data);
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        if good < data.len() {
            // A torn tail from a crash: drop it so new frames follow the last good one.
            file.set_len(good as u64)?;
            file.sync_all()?;
        }
        let wal = Self {
            path: path.to_owned(),
            file,
            pending: Vec::new(),
            pending_samples: Vec::new(),
        };
        Ok((wal, records))
    }

    pub(crate) fn log_series(&mut self, id: u64, labels: &Labels) {
        self.seal_samples();
        frame(&mut self.pending, &encode_series(id, labels));
    }

    pub(crate) fn log_sample(&mut self, id: u64, t: i64, v: f64) {
        self.pending_samples.push((id, t, v));
    }

    /// Bytes waiting for the next flush.
    pub(crate) fn pending_bytes(&self) -> usize {
        self.pending.len() + self.pending_samples.len() * 20
    }

    fn seal_samples(&mut self) {
        if !self.pending_samples.is_empty() {
            let payload = encode_samples(&self.pending_samples);
            frame(&mut self.pending, &payload);
            self.pending_samples.clear();
        }
    }

    /// Writes and `fsync`s everything appended so far.
    pub(crate) fn flush(&mut self) -> Result<(), TsdbError> {
        self.seal_samples();
        if self.pending.is_empty() {
            return Ok(());
        }
        self.file.write_all(&self.pending)?;
        self.file.sync_data()?;
        self.pending.clear();
        Ok(())
    }

    /// Replaces the log with exactly `records` (the head after a block cut): written to a
    /// temporary file, synced, then renamed over the log.
    pub(crate) fn rewrite(&mut self, records: &[WalRecord]) -> Result<(), TsdbError> {
        let tmp = self.path.with_extension("tmp");
        let mut buf = Vec::new();
        for record in records {
            match record {
                WalRecord::Series { id, labels } => frame(&mut buf, &encode_series(*id, labels)),
                WalRecord::Samples(s) => frame(&mut buf, &encode_samples(s)),
            }
        }
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&buf)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        if let Some(dir) = self.path.parent() {
            sync_dir(dir)?;
        }
        self.file = OpenOptions::new().append(true).open(&self.path)?;
        self.pending.clear();
        self.pending_samples.clear();
        Ok(())
    }

    pub(crate) fn size_on_disk(&self) -> u64 {
        self.file.metadata().map_or(0, |m| m.len())
    }
}

fn frame(out: &mut Vec<u8>, payload: &[u8]) {
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    out.extend_from_slice(payload);
}

fn encode_series(id: u64, labels: &Labels) -> Vec<u8> {
    let mut p = vec![REC_SERIES];
    put_uvarint(&mut p, id);
    put_uvarint(&mut p, labels.len() as u64);
    for (k, v) in labels {
        put_str(&mut p, k);
        put_str(&mut p, v);
    }
    p
}

fn encode_samples(samples: &[(u64, i64, f64)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(1 + samples.len() * 16);
    p.push(REC_SAMPLES);
    put_uvarint(&mut p, samples.len() as u64);
    for &(id, t, v) in samples {
        put_uvarint(&mut p, id);
        put_varint(&mut p, t);
        p.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    p
}

/// Reads frames until the end or the first bad one; returns them and the good byte length.
fn read_records(data: &[u8]) -> (Vec<WalRecord>, usize) {
    let mut out = Vec::new();
    let mut good = 0usize;
    let mut r = ByteReader::new(data);
    while !r.is_empty() {
        let Ok(record) = read_frame(&mut r) else {
            break;
        };
        out.push(record);
        good = r.position();
    }
    (out, good)
}

fn read_frame(r: &mut ByteReader<'_>) -> Result<WalRecord, TsdbError> {
    let len = usize::try_from(r.u32()?).map_err(|_| corrupt("frame length"))?;
    let crc = r.u32()?;
    let payload = r.take(len)?;
    if crc32fast::hash(payload) != crc {
        return Err(corrupt("wal frame checksum mismatch"));
    }
    let mut p = ByteReader::new(payload);
    match p.u8()? {
        REC_SERIES => {
            let id = p.uvarint()?;
            let n = p.usize()?;
            let mut labels = Labels::new();
            for _ in 0..n {
                let k = p.string()?;
                labels.insert(k, p.string()?);
            }
            Ok(WalRecord::Series { id, labels })
        }
        REC_SAMPLES => {
            let n = p.usize()?;
            let mut samples = Vec::with_capacity(n.min(1 << 20));
            for _ in 0..n {
                let id = p.uvarint()?;
                let t = p.varint()?;
                samples.push((id, t, f64::from_bits(p.u64()?)));
            }
            Ok(WalRecord::Samples(samples))
        }
        other => Err(corrupt(format!("unknown wal record type {other}"))),
    }
}
