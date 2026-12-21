//! Gorilla-style chunks (Facebook's Gorilla paper, as Prometheus' XOR chunk).
//!
//! Layout: a 2-byte big-endian sample count, then a bit stream:
//! - sample 0: timestamp as a zigzag varint, value as its 64 raw bits;
//! - sample 1: timestamp delta as a zigzag varint, value XOR-encoded;
//! - sample n ≥ 2: delta-of-delta in buckets (`0`; `10`+14 bits; `110`+17; `1110`+20;
//!   `1111`+64), value XOR-encoded.
//!
//! A value is XOR-ed with the previous one: `0` when equal; `10` + the meaningful bits when they
//! fit the previous leading/trailing-zero window; `11` + 5 bits of leading zeros + 6 bits of
//! length + the meaningful bits otherwise. Bit patterns round-trip exactly, so `NaN` payloads
//! (the staleness marker) survive. Arithmetic wraps, so any `i64` timestamps round-trip.

use crate::bits::{BitReader, BitWriter, unzigzag, zigzag};
use crate::error::{TsdbError, corrupt};
use crate::model::Sample;

/// The most samples a chunk holds (as Prometheus).
pub const MAX_CHUNK_SAMPLES: usize = 120;

const DOD_BUCKETS: [(u8, u64, u8); 3] = [(14, 0b10, 2), (17, 0b110, 3), (20, 0b1110, 4)];

/// Builds one chunk.
#[derive(Debug)]
pub struct ChunkEncoder {
    w: BitWriter,
    count: u16,
    t: i64,
    delta: i64,
    v: u64,
    leading: u8,
    trailing: u8,
}

impl Default for ChunkEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkEncoder {
    pub fn new() -> Self {
        Self {
            w: BitWriter::from_bytes(vec![0, 0]),
            count: 0,
            t: 0,
            delta: 0,
            v: 0,
            leading: u8::MAX,
            trailing: 0,
        }
    }

    pub fn len(&self) -> usize {
        usize::from(self.count)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Appends a sample (callers keep timestamps increasing; any order still round-trips).
    pub fn append(&mut self, t: i64, value: f64) {
        let bits = value.to_bits();
        match self.count {
            0 => {
                self.w.write_uvarint(zigzag(t));
                self.w.write_bits(bits, 64);
            }
            1 => {
                let delta = t.wrapping_sub(self.t);
                self.w.write_uvarint(zigzag(delta));
                self.write_value(bits);
                self.delta = delta;
            }
            _ => {
                let delta = t.wrapping_sub(self.t);
                self.write_dod(delta.wrapping_sub(self.delta));
                self.write_value(bits);
                self.delta = delta;
            }
        }
        self.t = t;
        self.v = bits;
        self.count = self.count.saturating_add(1);
    }

    fn write_dod(&mut self, dod: i64) {
        if dod == 0 {
            self.w.write_bit(false);
            return;
        }
        for (width, prefix, prefix_len) in DOD_BUCKETS {
            let half = 1i64 << (width - 1);
            if dod >= -half && dod < half {
                self.w.write_bits(prefix, prefix_len);
                self.w
                    .write_bits(dod.cast_unsigned() & ((1u64 << width) - 1), width);
                return;
            }
        }
        self.w.write_bits(0b1111, 4);
        self.w.write_bits(dod.cast_unsigned(), 64);
    }

    fn write_value(&mut self, bits: u64) {
        let xor = bits ^ self.v;
        if xor == 0 {
            self.w.write_bit(false);
            return;
        }
        self.w.write_bit(true);
        let leading = u8::try_from(xor.leading_zeros().min(31)).unwrap_or(31);
        let trailing = u8::try_from(xor.trailing_zeros()).unwrap_or(0);
        if self.leading != u8::MAX && leading >= self.leading && trailing >= self.trailing {
            self.w.write_bit(false);
            let sig = 64 - self.leading - self.trailing;
            self.w.write_bits(xor >> self.trailing, sig);
            return;
        }
        self.leading = leading;
        self.trailing = trailing;
        self.w.write_bit(true);
        self.w.write_bits(u64::from(leading), 5);
        let sig = 64 - leading - trailing;
        // 64 meaningful bits are written as 0: a 6-bit field holds 0..=63.
        self.w.write_bits(u64::from(sig % 64), 6);
        self.w.write_bits(xor >> trailing, sig);
    }

    /// The finished chunk's bytes.
    pub fn finish(self) -> Vec<u8> {
        let mut bytes = self.w.into_bytes();
        let count = self.count.to_be_bytes();
        bytes[0] = count[0];
        bytes[1] = count[1];
        bytes
    }

    /// Bytes the chunk takes so far.
    pub fn byte_len(&self) -> usize {
        self.w.bytes().len()
    }
}

/// Decodes a whole chunk.
pub fn decode_chunk(data: &[u8]) -> Result<Vec<Sample>, TsdbError> {
    let (&hi, &lo) = data
        .first()
        .zip(data.get(1))
        .ok_or_else(|| corrupt("chunk too short"))?;
    let count = usize::from(u16::from_be_bytes([hi, lo]));
    let mut r = BitReader::new(data);
    r.skip_bytes(2);
    let mut out = Vec::with_capacity(count);
    decode_into(&mut r, count, &mut out).ok_or_else(|| corrupt("chunk bit stream ends early"))?;
    Ok(out)
}

#[derive(Debug, Default)]
struct XorState {
    v: u64,
    leading: u8,
    trailing: u8,
}

fn decode_into(r: &mut BitReader<'_>, count: usize, out: &mut Vec<Sample>) -> Option<()> {
    if count == 0 {
        return Some(());
    }
    let mut t = unzigzag(r.read_uvarint()?);
    let mut st = XorState {
        v: r.read_bits(64)?,
        ..XorState::default()
    };
    out.push((t, f64::from_bits(st.v)));
    let mut delta = 0i64;
    for i in 1..count {
        if i == 1 {
            delta = unzigzag(r.read_uvarint()?);
        } else {
            delta = delta.wrapping_add(read_dod(r)?);
        }
        t = t.wrapping_add(delta);
        read_value(r, &mut st)?;
        out.push((t, f64::from_bits(st.v)));
    }
    Some(())
}

fn read_dod(r: &mut BitReader<'_>) -> Option<i64> {
    let mut ones = 0u8;
    while ones < 4 && r.read_bit()? {
        ones += 1;
    }
    let width = match ones {
        0 => return Some(0),
        1 => 14,
        2 => 17,
        3 => 20,
        _ => return Some(r.read_bits(64)?.cast_signed()),
    };
    let raw = r.read_bits(width)?;
    // Sign-extend a `width`-bit two's complement number.
    let shift = 64 - u32::from(width);
    Some((raw << shift).cast_signed() >> shift)
}

fn read_value(r: &mut BitReader<'_>, st: &mut XorState) -> Option<()> {
    if !r.read_bit()? {
        return Some(());
    }
    if r.read_bit()? {
        st.leading = u8::try_from(r.read_bits(5)?).ok()?;
        let mut sig = u8::try_from(r.read_bits(6)?).ok()?;
        if sig == 0 {
            sig = 64;
        }
        st.trailing = 64u8.checked_sub(st.leading)?.checked_sub(sig)?;
    }
    let sig = 64u8.checked_sub(st.leading)?.checked_sub(st.trailing)?;
    let bits = r.read_bits(sig)?;
    st.v ^= bits.checked_shl(u32::from(st.trailing)).unwrap_or(0);
    Some(())
}

/// Encodes samples into chunks of at most `max_samples` each.
pub fn encode_chunks(samples: &[Sample], max_samples: usize) -> Vec<EncodedChunk> {
    samples
        .chunks(max_samples.max(1))
        .filter_map(|part| {
            let (first, last) = (part.first()?, part.last()?);
            let mut enc = ChunkEncoder::new();
            for &(t, v) in part {
                enc.append(t, v);
            }
            Some(EncodedChunk {
                mint: first.0,
                maxt: last.0,
                bytes: enc.finish(),
            })
        })
        .collect()
}

/// One encoded chunk and its time span (inclusive).
#[derive(Debug, Clone)]
pub struct EncodedChunk {
    pub mint: i64,
    pub maxt: i64,
    pub bytes: Vec<u8>,
}
