//! Immutable blocks: a directory holding `chunks`, `index` and `meta.json`.
//!
//! - `chunks`: every chunk's bytes back to back (see [`crate::chunk`]).
//! - `index`: magic `BTSI`, version byte, a symbol table (every label name and value once), then
//!   per series (sorted by labels) its label pairs as symbol ids and its chunk references
//!   (`mint`, `maxt - mint`, offset, length, crc32 of the chunk), then a crc32 of the whole index.
//! - `meta.json`: time range `[mint, maxt)`, resolution (0 = raw), counts and the blocks it
//!   replaced (`sources`).
//!
//! A block is written into `.tmp-<name>`, every file `fsync`ed, then renamed to `<name>` and the
//! parent directory `fsync`ed: a crash leaves either no block or a whole one, never half of one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bits::{ByteReader, put_str, put_uvarint, put_varint};
use crate::chunk::{decode_chunk, encode_chunks};
use crate::error::{TsdbError, corrupt};
use crate::fsutil::{dir_size, sync_dir};
use crate::model::{Labels, Sample};

const INDEX_MAGIC: &[u8; 4] = b"BTSI";
const INDEX_VERSION: u8 = 1;
/// Prefix of a block directory still being written.
pub(crate) const TMP_PREFIX: &str = ".tmp-";

/// What `meta.json` holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockMeta {
    pub version: u32,
    /// First millisecond the block covers.
    pub mint: i64,
    /// End of the block's range, exclusive.
    pub maxt: i64,
    /// Sample resolution in ms: 0 for raw samples, else the downsampling step.
    pub resolution_ms: i64,
    pub num_series: u64,
    pub num_samples: u64,
    pub num_chunks: u64,
    /// How many compactions led to this block (1 for a block cut from the head).
    pub level: u32,
    /// Blocks this one replaces (by compaction or downsampling); deleted once it exists.
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ChunkRef {
    pub(crate) mint: i64,
    pub(crate) maxt: i64,
    offset: u64,
    len: u32,
    crc: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct BlockSeries {
    pub(crate) labels: Labels,
    pub(crate) chunks: Vec<ChunkRef>,
}

/// An opened block: its meta and index in memory, chunk bytes read on demand.
#[derive(Debug)]
pub(crate) struct Block {
    pub(crate) name: String,
    dir: PathBuf,
    pub(crate) meta: BlockMeta,
    pub(crate) series: Vec<BlockSeries>,
    pub(crate) bytes: u64,
}

/// Input of [`write_block`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewBlock<'a> {
    pub(crate) mint: i64,
    pub(crate) maxt: i64,
    pub(crate) resolution_ms: i64,
    pub(crate) level: u32,
    pub(crate) sources: &'a [String],
    pub(crate) chunk_samples: usize,
}

/// Writes a block atomically under `blocks_dir/<name>` and opens it.
pub(crate) fn write_block(
    blocks_dir: &Path,
    name: &str,
    spec: NewBlock<'_>,
    series: &BTreeMap<Labels, Vec<Sample>>,
) -> Result<Block, TsdbError> {
    let tmp = blocks_dir.join(format!("{TMP_PREFIX}{name}"));
    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::create_dir_all(&tmp)?;
    let (chunks, entries) = encode_series(series, spec.chunk_samples);
    let num_samples = series.values().map(|s| s.len() as u64).sum();
    let num_chunks = entries.iter().map(|e| e.chunks.len() as u64).sum();
    write_synced(&tmp.join("chunks"), &chunks)?;
    write_synced(&tmp.join("index"), &encode_index(&entries))?;
    let meta = BlockMeta {
        version: 1,
        mint: spec.mint,
        maxt: spec.maxt,
        resolution_ms: spec.resolution_ms,
        num_series: entries.len() as u64,
        num_samples,
        num_chunks,
        level: spec.level,
        sources: spec.sources.to_vec(),
    };
    let json = serde_json::to_vec_pretty(&meta).map_err(|e| corrupt(e.to_string()))?;
    write_synced(&tmp.join("meta.json"), &json)?;
    sync_dir(&tmp)?;
    let dir = blocks_dir.join(name);
    fs::rename(&tmp, &dir)?;
    sync_dir(blocks_dir)?;
    Block::open(&dir)
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), TsdbError> {
    let mut f = File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

fn encode_series(
    series: &BTreeMap<Labels, Vec<Sample>>,
    chunk_samples: usize,
) -> (Vec<u8>, Vec<BlockSeries>) {
    let mut chunks = Vec::new();
    let mut entries = Vec::with_capacity(series.len());
    for (labels, samples) in series {
        if samples.is_empty() {
            continue;
        }
        let refs = encode_chunks(samples, chunk_samples)
            .into_iter()
            .map(|c| {
                let r = ChunkRef {
                    mint: c.mint,
                    maxt: c.maxt,
                    offset: chunks.len() as u64,
                    len: u32::try_from(c.bytes.len()).unwrap_or(u32::MAX),
                    crc: crc32fast::hash(&c.bytes),
                };
                chunks.extend_from_slice(&c.bytes);
                r
            })
            .collect();
        entries.push(BlockSeries {
            labels: labels.clone(),
            chunks: refs,
        });
    }
    (chunks, entries)
}

fn encode_index(entries: &[BlockSeries]) -> Vec<u8> {
    let symbols: BTreeSet<&str> = entries
        .iter()
        .flat_map(|e| e.labels.iter().flat_map(|(k, v)| [k.as_str(), v.as_str()]))
        .collect();
    let ids: BTreeMap<&str, u64> = symbols.iter().zip(0u64..).map(|(s, i)| (*s, i)).collect();
    let mut out = INDEX_MAGIC.to_vec();
    out.push(INDEX_VERSION);
    put_uvarint(&mut out, symbols.len() as u64);
    for s in &symbols {
        put_str(&mut out, s);
    }
    put_uvarint(&mut out, entries.len() as u64);
    for e in entries {
        put_uvarint(&mut out, e.labels.len() as u64);
        for (k, v) in &e.labels {
            put_uvarint(&mut out, ids.get(k.as_str()).copied().unwrap_or(0));
            put_uvarint(&mut out, ids.get(v.as_str()).copied().unwrap_or(0));
        }
        put_uvarint(&mut out, e.chunks.len() as u64);
        for c in &e.chunks {
            put_varint(&mut out, c.mint);
            put_varint(&mut out, c.maxt.wrapping_sub(c.mint));
            put_uvarint(&mut out, c.offset);
            put_uvarint(&mut out, u64::from(c.len));
            out.extend_from_slice(&c.crc.to_le_bytes());
        }
    }
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn decode_index(data: &[u8]) -> Result<Vec<BlockSeries>, TsdbError> {
    let body_len = data
        .len()
        .checked_sub(4)
        .ok_or_else(|| corrupt("index too short"))?;
    let (body, tail) = data.split_at(body_len);
    if crc32fast::hash(body).to_le_bytes() != tail {
        return Err(corrupt("index checksum mismatch"));
    }
    let mut r = ByteReader::new(body);
    if r.take(4)? != INDEX_MAGIC || r.u8()? != INDEX_VERSION {
        return Err(corrupt("not a blok-tsdb index"));
    }
    let n_symbols = r.usize()?;
    let mut symbols = Vec::with_capacity(n_symbols.min(1 << 20));
    for _ in 0..n_symbols {
        symbols.push(r.string()?);
    }
    let n_series = r.usize()?;
    let mut out = Vec::with_capacity(n_series.min(1 << 20));
    for _ in 0..n_series {
        out.push(decode_index_series(&mut r, &symbols)?);
    }
    Ok(out)
}

fn decode_index_series(
    r: &mut ByteReader<'_>,
    symbols: &[String],
) -> Result<BlockSeries, TsdbError> {
    let sym = |id: usize| {
        symbols
            .get(id)
            .cloned()
            .ok_or_else(|| corrupt("symbol id out of range"))
    };
    let n_labels = r.usize()?;
    let mut labels = Labels::new();
    for _ in 0..n_labels {
        let k = sym(r.usize()?)?;
        labels.insert(k, sym(r.usize()?)?);
    }
    let n_chunks = r.usize()?;
    let mut chunks = Vec::with_capacity(n_chunks.min(1 << 16));
    for _ in 0..n_chunks {
        let mint = r.varint()?;
        let maxt = mint.wrapping_add(r.varint()?);
        let offset = r.uvarint()?;
        let len = u32::try_from(r.uvarint()?).map_err(|_| corrupt("chunk length"))?;
        let crc = r.u32()?;
        chunks.push(ChunkRef {
            mint,
            maxt,
            offset,
            len,
            crc,
        });
    }
    Ok(BlockSeries { labels, chunks })
}

impl Block {
    /// Opens a block directory, checking its index checksum.
    pub(crate) fn open(dir: &Path) -> Result<Self, TsdbError> {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| corrupt("block directory name"))?
            .to_owned();
        let meta: BlockMeta = serde_json::from_slice(&fs::read(dir.join("meta.json"))?)
            .map_err(|e| corrupt(format!("{name}/meta.json: {e}")))?;
        let series = decode_index(&fs::read(dir.join("index"))?)
            .map_err(|e| corrupt(format!("{name}/index: {e}")))?;
        Ok(Self {
            name,
            dir: dir.to_owned(),
            meta,
            series,
            bytes: dir_size(dir),
        })
    }

    pub(crate) fn chunks_file(&self) -> Result<File, TsdbError> {
        Ok(File::open(self.dir.join("chunks"))?)
    }

    /// Samples of one series within `[start, end]`, reading only the chunks that overlap.
    pub(crate) fn read_series(
        &self,
        file: &mut File,
        series: &BlockSeries,
        start: i64,
        end: i64,
    ) -> Result<Vec<Sample>, TsdbError> {
        let mut out = Vec::new();
        for c in series
            .chunks
            .iter()
            .filter(|c| c.maxt >= start && c.mint <= end)
        {
            let mut buf = vec![0u8; c.len as usize];
            file.seek(SeekFrom::Start(c.offset))?;
            file.read_exact(&mut buf)?;
            if crc32fast::hash(&buf) != c.crc {
                return Err(corrupt(format!("{}: chunk checksum mismatch", self.name)));
            }
            out.extend(
                decode_chunk(&buf)?
                    .into_iter()
                    .filter(|(t, _)| *t >= start && *t <= end),
            );
        }
        Ok(out)
    }

    /// Every series with all its samples (for compaction and downsampling).
    pub(crate) fn read_all(&self) -> Result<BTreeMap<Labels, Vec<Sample>>, TsdbError> {
        let mut file = self.chunks_file()?;
        let mut out = BTreeMap::new();
        for s in &self.series {
            let samples = self.read_series(&mut file, s, i64::MIN, i64::MAX)?;
            out.insert(s.labels.clone(), samples);
        }
        Ok(out)
    }

    /// Deletes the block: renamed to a temporary name first, so a crash midway leaves a
    /// directory the next open removes, never a block missing files.
    pub(crate) fn delete(&self) -> Result<(), TsdbError> {
        let parent = self.dir.parent().unwrap_or(Path::new("."));
        let doomed = parent.join(format!("{TMP_PREFIX}del-{}", self.name));
        fs::rename(&self.dir, &doomed)?;
        sync_dir(parent)?;
        fs::remove_dir_all(&doomed)?;
        Ok(())
    }
}
