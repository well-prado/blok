//! Block buffers used again. A fresh 1 MiB buffer is 256 page faults and as many pages zeroed by
//! the kernel, on every block of every upload and download.

use std::sync::{Mutex, PoisonError};

use bytes::Bytes;

use crate::blob::BLOCK;

/// Buffers kept while idle: 64 MiB.
const KEEP: usize = 64;

static IDLE: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// A buffer of [`BLOCK`] bytes that goes back to the pool when dropped.
#[derive(Debug)]
pub struct Buffer {
    /// Always [`BLOCK`] long, whatever it held before in it.
    raw: Vec<u8>,
    used: usize,
}

impl Buffer {
    pub fn take() -> Self {
        let idle = IDLE.lock().unwrap_or_else(PoisonError::into_inner).pop();
        Self {
            raw: idle.unwrap_or_else(|| vec![0; BLOCK]),
            used: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.used
    }

    /// Copies as much of `bytes` as fits; answers how much.
    pub fn fill(&mut self, bytes: &[u8]) -> usize {
        let n = bytes.len().min(BLOCK - self.used);
        self.raw[self.used..self.used + n].copy_from_slice(&bytes[..n]);
        self.used += n;
        n
    }

    /// The first `len` bytes, to be written over in full.
    pub fn first(&mut self, len: usize) -> &mut [u8] {
        self.used = len.min(BLOCK);
        &mut self.raw[..self.used]
    }

    /// The bytes in it, without a copy.
    pub fn freeze(self) -> Bytes {
        Bytes::from_owner(self)
    }
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.raw[..self.used]
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let mut idle = IDLE.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < KEEP {
            idle.push(std::mem::take(&mut self.raw));
        }
    }
}
