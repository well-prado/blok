//! Bit and varint primitives for chunks, the index and the WAL.

use crate::error::{TsdbError, corrupt};

/// Appends bits most significant first.
#[derive(Debug, Default)]
pub(crate) struct BitWriter {
    buf: Vec<u8>,
    /// Free bits left in the last byte (0: the next bit starts a new byte).
    free: u8,
}

impl BitWriter {
    pub(crate) fn from_bytes(buf: Vec<u8>) -> Self {
        Self { buf, free: 0 }
    }

    pub(crate) fn write_bit(&mut self, bit: bool) {
        self.write_bits(u64::from(bit), 1);
    }

    /// Writes the low `n` bits of `value` (`n` ≤ 64).
    pub(crate) fn write_bits(&mut self, value: u64, n: u8) {
        let mut left = n;
        while left > 0 {
            if self.free == 0 {
                self.buf.push(0);
                self.free = 8;
            }
            let take = left.min(self.free);
            let shift = left - take;
            let mask = if take == 64 {
                u64::MAX
            } else {
                (1u64 << take) - 1
            };
            let part = (value >> shift) & mask;
            let pos = self.free - take;
            if let Some(last) = self.buf.last_mut() {
                // `part` holds at most 8 bits here (take ≤ free ≤ 8).
                *last |= u8::try_from(part << pos).unwrap_or(0);
            }
            self.free -= take;
            left -= take;
        }
    }

    pub(crate) fn write_uvarint(&mut self, mut value: u64) {
        loop {
            let byte = value & 0x7f;
            value >>= 7;
            if value == 0 {
                self.write_bits(byte, 8);
                return;
            }
            self.write_bits(byte | 0x80, 8);
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.buf
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Reads bits most significant first.
#[derive(Debug)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn skip_bytes(&mut self, n: usize) {
        self.pos += n * 8;
    }

    pub(crate) fn read_bit(&mut self) -> Option<bool> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Some(bit == 1)
    }

    pub(crate) fn read_bits(&mut self, n: u8) -> Option<u64> {
        let mut out = 0u64;
        let mut left = n;
        while left > 0 {
            let byte = *self.data.get(self.pos / 8)?;
            let offset = u8::try_from(self.pos % 8).ok()?;
            let avail = 8 - offset;
            let take = left.min(avail);
            let shifted = u64::from(byte >> (avail - take)) & ((1u64 << take) - 1);
            out = (out << take) | shifted;
            self.pos += usize::from(take);
            left -= take;
        }
        Some(out)
    }

    pub(crate) fn read_uvarint(&mut self) -> Option<u64> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.read_bits(8)?;
            out |= (byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(out);
            }
        }
        None
    }
}

pub(crate) fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)).cast_unsigned()
}

pub(crate) fn unzigzag(v: u64) -> i64 {
    (v >> 1).cast_signed() ^ -((v & 1).cast_signed())
}

pub(crate) fn put_uvarint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

pub(crate) fn put_varint(out: &mut Vec<u8>, value: i64) {
    put_uvarint(out, zigzag(value));
}

pub(crate) fn put_str(out: &mut Vec<u8>, s: &str) {
    put_uvarint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A cursor over a byte slice that fails with `Corrupt` instead of panicking.
#[derive(Debug)]
pub(crate) struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], TsdbError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| corrupt("length overflow"))?;
        let out = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| corrupt("truncated data"))?;
        self.pos = end;
        Ok(out)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, TsdbError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u32(&mut self) -> Result<u32, TsdbError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, TsdbError> {
        let b = self.take(8)?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(b);
        Ok(u64::from_le_bytes(arr))
    }

    pub(crate) fn uvarint(&mut self) -> Result<u64, TsdbError> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = u64::from(self.u8()?);
            out |= (byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
        }
        Err(corrupt("varint too long"))
    }

    pub(crate) fn varint(&mut self) -> Result<i64, TsdbError> {
        Ok(unzigzag(self.uvarint()?))
    }

    pub(crate) fn usize(&mut self) -> Result<usize, TsdbError> {
        usize::try_from(self.uvarint()?).map_err(|_| corrupt("length out of range"))
    }

    pub(crate) fn string(&mut self) -> Result<String, TsdbError> {
        let len = self.usize()?;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| corrupt("string is not UTF-8"))
    }
}
