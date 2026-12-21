//! What a blob is: 1 MiB blocks, the SHA-256 of each, and a name made from that list.
//!
//! The name is the SHA-256 of the format tag, the length and the block digests. A reader that
//! knows the name checks the list of digests against it, then each block against its digest: a
//! range read checks only the blocks it touches, and nothing unchecked is ever sent.

use bytes::Bytes;
use ring::digest::{Context, SHA256, digest};

use crate::StoreError;

/// Bytes per block; only the last block of a blob is shorter.
pub const BLOCK: usize = 1 << 20;
const TAG: &[u8; 8] = b"BLOKBLB1";
/// Length (u64), number of blocks (u32) and the tag, at the very end of a blob's file.
pub const TAIL: usize = 8 + 4 + 8;

pub type Digest = [u8; 32];

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> Digest {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, bytes).as_ref());
    out
}

/// Lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

/// Whether `id` is a blob's name (64 lower-case hex digits). Names come from the index and, on the
/// replica API, from the network, and end up in a file's path.
pub fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A block with its digest.
#[derive(Debug, Clone)]
pub struct Block {
    pub bytes: Bytes,
    pub digest: Digest,
}

impl Block {
    pub fn new(bytes: Bytes) -> Self {
        let digest = sha256(&bytes);
        Self { bytes, digest }
    }
}

/// A blob's length and block digests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub len: u64,
    pub digests: Vec<Digest>,
}

impl Manifest {
    pub fn push(&mut self, block: &Block) {
        self.len += block.bytes.len() as u64;
        self.digests.push(block.digest);
    }

    /// The blob's name.
    pub fn id(&self) -> String {
        let mut ctx = Context::new(&SHA256);
        ctx.update(TAG);
        ctx.update(&self.len.to_le_bytes());
        for d in &self.digests {
            ctx.update(d);
        }
        hex(ctx.finish().as_ref())
    }

    /// The digests and the tail, as they follow the content in a blob's file.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.digests.len() * 32 + TAIL);
        for d in &self.digests {
            out.extend_from_slice(d);
        }
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.digests.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(TAG);
        out
    }

    /// Reads what [`Self::encode`] wrote and checks it against the name `id`.
    pub fn decode(raw: &[u8], id: &str) -> Result<Self, StoreError> {
        let bad = |why: &str| StoreError::Corrupt(format!("{id}: {why}"));
        let (len, blocks) = decode_tail(raw).ok_or_else(|| bad("no blob tail"))?;
        if raw.len() != blocks * 32 + TAIL || blocks as u64 != len.div_ceil(BLOCK as u64) {
            return Err(bad("the block list has the wrong length"));
        }
        let mut manifest = Self {
            len,
            digests: Vec::with_capacity(blocks),
        };
        for d in raw[..blocks * 32].chunks_exact(32) {
            let mut digest = [0; 32];
            digest.copy_from_slice(d);
            manifest.digests.push(digest);
        }
        if manifest.id() == id {
            Ok(manifest)
        } else {
            Err(bad("the block list is not the one it was named by"))
        }
    }

    /// Where block `index` starts and how long it is.
    pub fn extent(&self, index: usize) -> (u64, usize) {
        let start = index as u64 * BLOCK as u64;
        let left = self.len.saturating_sub(start);
        (
            start,
            usize::try_from(left).unwrap_or(usize::MAX).min(BLOCK),
        )
    }

    /// `bytes` when they are block `index`.
    pub fn check(&self, index: usize, bytes: Bytes, id: &str) -> Result<Bytes, StoreError> {
        if self.digests.get(index) == Some(&sha256(&bytes)) {
            Ok(bytes)
        } else {
            Err(StoreError::Corrupt(format!(
                "{id}: block {index} is not the one written"
            )))
        }
    }
}

/// The length and number of blocks in the last [`TAIL`] bytes of `raw`.
pub fn decode_tail(raw: &[u8]) -> Option<(u64, usize)> {
    let tail = raw.get(raw.len().checked_sub(TAIL)?..)?;
    let len = u64::from_le_bytes(tail[..8].try_into().ok()?);
    let blocks = u32::from_le_bytes(tail[8..12].try_into().ok()?);
    (&tail[12..] == TAG).then_some((len, usize::try_from(blocks).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(content: &[u8]) -> Manifest {
        let mut m = Manifest::default();
        for chunk in content.chunks(BLOCK) {
            m.push(&Block::new(Bytes::copy_from_slice(chunk)));
        }
        m
    }

    #[test]
    fn round_trip_and_name() {
        let m = manifest(&vec![7; BLOCK * 2 + 5]);
        assert_eq!(m.digests.len(), 3);
        let id = m.id();
        assert!(valid_id(&id));
        assert_eq!(Manifest::decode(&m.encode(), &id).ok(), Some(m.clone()));
        assert_eq!(m.extent(2), (BLOCK as u64 * 2, 5));
        assert_ne!(manifest(&vec![7; BLOCK * 2 + 4]).id(), id);
    }

    #[test]
    fn any_flipped_bit_of_the_list_is_seen() {
        let m = manifest(b"hello");
        let (raw, id) = (m.encode(), m.id());
        for i in 0..raw.len() {
            let mut bad = raw.clone();
            bad[i] ^= 1;
            assert!(Manifest::decode(&bad, &id).is_err(), "byte {i}");
        }
        assert!(Manifest::decode(&raw[1..], &id).is_err());
        assert!(Manifest::decode(&[], &id).is_err());
    }
}
