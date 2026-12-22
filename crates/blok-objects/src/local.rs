//! A replica on a folder of this host.
//!
//! A blob is written to `tmp/`, `fsync`ed, renamed to `blobs/<3 hex>/<name>` and its folder
//! `fsync`ed: a name in `blobs/` is always a whole blob, whatever killed the writer.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use bytes::Bytes;
use nix::fcntl::{Flock, FlockArg};

use crate::StoreError;
use crate::blob::{BLOCK, Block, Manifest, TAIL, decode_tail, valid_id};
use crate::buffers::Buffer;
use crate::replica::{Found, Health, Replica, Sink, Space};

/// Folders under `blobs/`, by the first three hex digits of the name.
const SHARDS: usize = 4096;
const LOCKS: usize = 64;
/// Reads of at least this many bytes use a block buffer.
const POOLED: usize = 256 << 10;

#[derive(Debug)]
struct Inner {
    root: PathBuf,
    next_tmp: AtomicU64,
    /// Taken around "is it old? then delete it" and around the rename that makes a blob new again.
    locks: Vec<Mutex<()>>,
    /// Held as long as the store is open: two processes on one folder would delete each other's
    /// temporary files. `None`: opened only to read.
    lock: Option<Flock<File>>,
}

/// Blobs in a folder. One process at a time opens it to write.
#[derive(Debug, Clone)]
pub struct LocalStore(Arc<Inner>);

impl LocalStore {
    /// Opens (or creates) the folder and deletes what an interrupted write left in `tmp/`.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(root.join("tmp"))?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("lock"))?;
        let lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| {
            StoreError::Replica(format!(
                "{} is in use by another process ({e})",
                root.display()
            ))
        })?;
        for entry in fs::read_dir(root.join("tmp"))? {
            fs::remove_file(entry?.path())?;
        }
        // Made up front, so that writing a blob never has to make its folder's name durable too.
        let blobs = root.join("blobs");
        if !blobs.join(shard_name(SHARDS - 1)).is_dir() {
            for shard in 0..SHARDS {
                fs::create_dir_all(blobs.join(shard_name(shard)))?;
            }
            File::open(&blobs)?.sync_all()?;
            File::open(root)?.sync_all()?;
        }
        Ok(Self::at(root, Some(lock)))
    }

    /// Opens a folder another process may be writing, only to read: a blob in it is whole and
    /// never changes.
    pub fn open_to_read(root: &Path) -> Result<Self, StoreError> {
        if root.join("blobs").is_dir() {
            Ok(Self::at(root, None))
        } else {
            Err(StoreError::Replica(format!(
                "{} holds no blobs",
                root.display()
            )))
        }
    }

    fn at(root: &Path, lock: Option<Flock<File>>) -> Self {
        Self(Arc::new(Inner {
            root: root.to_path_buf(),
            next_tmp: AtomicU64::new(0),
            locks: (0..LOCKS).map(|_| Mutex::new(())).collect(),
            lock,
        }))
    }

    fn writable(&self) -> Result<(), StoreError> {
        if self.0.lock.is_some() {
            Ok(())
        } else {
            Err(StoreError::Replica(format!(
                "{} is open only to read",
                self.0.root.display()
            )))
        }
    }

    /// Where the blob's file is.
    pub fn path(&self, blob: &str) -> Result<PathBuf, StoreError> {
        self.0.path(blob)
    }

    /// Bytes of the blob's content, unchecked: for a caller that has their digest.
    pub(crate) async fn raw(&self, blob: &str, at: u64, len: usize) -> Result<Bytes, StoreError> {
        let blob = blob.to_owned();
        self.run(move |s| {
            let file = File::open(s.path(&blob)?)?;
            read_at(&file, at, len, &blob)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let inner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || work(&inner)).await?
    }
}

fn shard_name(shard: usize) -> String {
    format!("{shard:03x}")
}

impl Inner {
    fn path(&self, blob: &str) -> Result<PathBuf, StoreError> {
        if valid_id(blob) {
            Ok(self.root.join("blobs").join(&blob[..3]).join(blob))
        } else {
            Err(StoreError::Replica("not a blob's name".to_owned()))
        }
    }

    fn lock(&self, blob: &str) -> MutexGuard<'_, ()> {
        let slot = usize::from_str_radix(blob.get(..3).unwrap_or("0"), 16).unwrap_or(0) % LOCKS;
        self.locks[slot]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, blob: &str, index: usize) -> Result<(Manifest, Bytes), StoreError> {
        let file = File::open(self.path(blob)?)?;
        let size = file.metadata()?.len();
        if size <= (BLOCK + 32 + TAIL) as u64 {
            return open_small(&file, size, blob, index);
        }
        let manifest = read_manifest(&file, size, blob)?;
        let bytes = read_block(&file, &manifest, index, blob)?;
        Ok((manifest, bytes))
    }

    fn check(&self, blob: &str, deep: bool) -> Result<Health, StoreError> {
        let result = (|| {
            let file = File::open(self.path(blob)?)?;
            let manifest = read_manifest(&file, file.metadata()?.len(), blob)?;
            if deep {
                for index in 0..manifest.digests.len() {
                    read_block(&file, &manifest, index, blob)?;
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(Health::Ok),
            Err(StoreError::Missing) => Ok(Health::Missing),
            Err(StoreError::Corrupt(_)) => Ok(Health::Corrupt),
            Err(e) => Err(e),
        }
    }

    fn remove(&self, blob: &str, before_ms: i64) -> Result<bool, StoreError> {
        let path = self.path(blob)?;
        let _guard = self.lock(blob);
        match fs::metadata(&path) {
            Ok(meta) if written_ms(&meta) < before_ms => {
                fs::remove_file(&path)?;
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn list(&self, after: &str, limit: usize) -> Result<Vec<Found>, StoreError> {
        let first = after
            .get(..3)
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .unwrap_or(0);
        let mut out = Vec::new();
        for shard in first..SHARDS {
            let mut names = Vec::new();
            for entry in fs::read_dir(self.root.join("blobs").join(shard_name(shard)))? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if valid_id(&name) && name.as_str() > after {
                    // Deleted since the folder was read: not found.
                    let Ok(meta) = entry.metadata() else { continue };
                    names.push(Found {
                        blob: name,
                        written_ms: written_ms(&meta),
                    });
                }
            }
            names.sort_by(|a, b| a.blob.cmp(&b.blob));
            out.append(&mut names);
            if out.len() >= limit {
                out.truncate(limit);
                break;
            }
        }
        Ok(out)
    }
}

fn written_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// `len` bytes from `at`. A file that ends early is a blob that was cut, not a missing one.
fn read_at(file: &File, at: u64, len: usize, blob: &str) -> Result<Bytes, StoreError> {
    let read = |buf: &mut [u8]| {
        file.read_exact_at(buf, at).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                StoreError::Corrupt(format!("{blob}: the file ends early"))
            } else {
                StoreError::Io(e)
            }
        })
    };
    if (POOLED..=BLOCK).contains(&len) {
        let mut buffer = Buffer::take();
        read(buffer.first(len))?;
        return Ok(buffer.freeze());
    }
    let mut raw = vec![0; len];
    read(&mut raw)?;
    Ok(raw.into())
}

/// A blob of one block, read in one go.
fn open_small(
    file: &File,
    size: u64,
    blob: &str,
    index: usize,
) -> Result<(Manifest, Bytes), StoreError> {
    let raw = read_at(file, 0, usize::try_from(size).unwrap_or(0), blob)?;
    let split = raw
        .len()
        .checked_sub(32 + TAIL)
        .ok_or_else(|| StoreError::Corrupt(format!("{blob}: the file ends early")))?;
    let manifest = Manifest::decode(&raw[split..], blob)?;
    let bytes = manifest.check(index, raw.slice(..split), blob)?;
    Ok((manifest, bytes))
}

fn read_manifest(file: &File, size: u64, blob: &str) -> Result<Manifest, StoreError> {
    let cut = || StoreError::Corrupt(format!("{blob}: no blob tail"));
    let tail_at = size.checked_sub(TAIL as u64).ok_or_else(cut)?;
    let (_, blocks) = decode_tail(&read_at(file, tail_at, TAIL, blob)?).ok_or_else(cut)?;
    let len = blocks * 32 + TAIL;
    let at = size.checked_sub(len as u64).ok_or_else(cut)?;
    let manifest = Manifest::decode(&read_at(file, at, len, blob)?, blob)?;
    if manifest.len == at {
        Ok(manifest)
    } else {
        Err(cut())
    }
}

fn read_block(
    file: &File,
    manifest: &Manifest,
    index: usize,
    blob: &str,
) -> Result<Bytes, StoreError> {
    let (at, len) = manifest.extent(index);
    manifest.check(index, read_at(file, at, len, blob)?, blob)
}

/// The temporary file of a blob being written; deleted when dropped before the rename.
#[derive(Debug)]
struct Tmp {
    path: PathBuf,
    file: File,
    renamed: bool,
}

impl Drop for Tmp {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug)]
struct LocalSink {
    store: Arc<Inner>,
    tmp: Option<Tmp>,
    /// The last block, kept back so that a blob of one block is written in one go.
    held: Option<Block>,
}

fn write_block(store: &Inner, tmp: Option<Tmp>, block: Option<Block>) -> Result<Tmp, StoreError> {
    let mut tmp = if let Some(tmp) = tmp {
        tmp
    } else {
        let n = store.next_tmp.fetch_add(1, Ordering::Relaxed);
        let path = store.root.join("tmp").join(n.to_string());
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Tmp {
            path,
            file,
            renamed: false,
        }
    };
    if let Some(block) = block {
        tmp.file.write_all(&block.bytes)?;
    }
    Ok(tmp)
}

#[async_trait]
impl Sink for LocalSink {
    async fn write(&mut self, block: Block) -> Result<(), StoreError> {
        if let Some(previous) = self.held.replace(block) {
            let (store, tmp) = (Arc::clone(&self.store), self.tmp.take());
            self.tmp = Some(
                tokio::task::spawn_blocking(move || write_block(&store, tmp, Some(previous)))
                    .await??,
            );
        }
        Ok(())
    }

    async fn finish(
        mut self: Box<Self>,
        manifest: &Manifest,
        blob: &str,
    ) -> Result<(), StoreError> {
        let path = self.store.path(blob)?;
        let (raw, blob) = (manifest.encode(), blob.to_owned());
        tokio::task::spawn_blocking(move || {
            let mut tmp = write_block(&self.store, self.tmp.take(), self.held.take())?;
            tmp.file.write_all(&raw)?;
            tmp.file.sync_all()?;
            {
                let _guard = self.store.lock(&blob);
                // Over an existing copy too: it is the same bytes, and the new date keeps the
                // collector away until the index refers to it.
                fs::rename(&tmp.path, &path)?;
                tmp.renamed = true;
            }
            if let Some(dir) = path.parent() {
                File::open(dir)?.sync_all()?;
            }
            Ok(())
        })
        .await?
    }
}

#[async_trait]
impl Replica for LocalStore {
    async fn begin(&self) -> Result<Box<dyn Sink>, StoreError> {
        self.writable()?;
        Ok(Box::new(LocalSink {
            store: Arc::clone(&self.0),
            tmp: None,
            held: None,
        }))
    }

    async fn open(&self, blob: &str, index: usize) -> Result<(Manifest, Bytes), StoreError> {
        let blob = blob.to_owned();
        self.run(move |s| s.open(&blob, index)).await
    }

    async fn block(
        &self,
        blob: &str,
        manifest: &Manifest,
        index: usize,
    ) -> Result<Bytes, StoreError> {
        // Only this block's digest is needed: the manifest was checked when it was opened.
        let (blob, extent, digest) = (
            blob.to_owned(),
            manifest.extent(index),
            manifest.digests.get(index).copied(),
        );
        self.run(move |s| {
            let file = File::open(s.path(&blob)?)?;
            let block = Block::new(read_at(&file, extent.0, extent.1, &blob)?);
            if Some(block.digest) == digest {
                Ok(block.bytes)
            } else {
                Err(StoreError::Corrupt(format!(
                    "{blob}: block {index} is not the one written"
                )))
            }
        })
        .await
    }

    async fn check(&self, blob: &str, deep: bool) -> Result<Health, StoreError> {
        let blob = blob.to_owned();
        self.run(move |s| s.check(&blob, deep)).await
    }

    async fn remove(&self, blob: &str, before_ms: i64) -> Result<bool, StoreError> {
        self.writable()?;
        let blob = blob.to_owned();
        self.run(move |s| s.remove(&blob, before_ms)).await
    }

    async fn list(&self, after: &str, limit: usize) -> Result<Vec<Found>, StoreError> {
        let after = after.to_owned();
        self.run(move |s| s.list(&after, limit)).await
    }

    async fn space(&self) -> Result<Space, StoreError> {
        self.run(|s| {
            let v = nix::sys::statvfs::statvfs(&s.root)
                .map_err(|e| StoreError::Io(std::io::Error::from(e)))?;
            // The field widths differ between Linux and macOS.
            #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
            let unit = v.fragment_size() as u64;
            #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
            Ok(Space {
                free: v.blocks_available() as u64 * unit,
                total: v.blocks() as u64 * unit,
            })
        })
        .await
    }

    fn is_local(&self) -> bool {
        true
    }
}
