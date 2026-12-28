//! The disk the copies of the repositories share, in a Studio of many projects (BLOK-640). A copy is
//! what its repository has: to make room, the one used longest ago goes, and it is fetched again when somebody
//! works in its project. Nobody's session ends.

use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex as Held, PoisonError, Weak};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use super::{State, refuse};

const MB: u64 = 1024 * 1024;
/// A disk gives a file, and a folder, at least this.
const BLOCK: u64 = 4096;
/// Whoever finds the disk taken by copies in use waits this long.
const WAITS: Duration = Duration::from_secs(10);
const AGAIN: Duration = Duration::from_millis(100);

/// What a set of files takes on disk, with their folders. Exact when they come in order; when they
/// do not, a folder counts more than once.
#[derive(Default)]
pub(super) struct Blocks {
    folder: String,
    pub bytes: u64,
}

impl Blocks {
    pub(super) fn add(&mut self, file: &str, bytes: usize) {
        let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
        let had = self.folder.split('/').zip(folder.split('/'));
        let had = had.take_while(|(old, new)| old == new).count();
        let new = folder.split('/').count().saturating_sub(had) as u64;
        folder.clone_into(&mut self.folder);
        self.bytes += (bytes as u64).div_ceil(BLOCK).max(1) * BLOCK + new * BLOCK;
    }

    pub(super) fn of<'a>(files: impl IntoIterator<Item = (&'a String, &'a String)>) -> u64 {
        let mut blocks = Self::default();
        for (file, text) in files {
            blocks.add(file, text.len());
        }
        blocks.bytes
    }
}

/// The room there is, in MB; without a number, as much as is asked for.
pub(crate) struct Disk {
    room: Arc<Semaphore>,
    most: u32,
    copies: Held<Vec<Weak<Mutex<State>>>>,
}

impl Disk {
    /// Of a process that has `disk` bytes, a quarter of which is left alone.
    pub(crate) fn new(disk: Option<u64>) -> Self {
        remove_left(&std::env::temp_dir());
        let most = disk.map(|all| (all / 4 * 3 / MB).max(1));
        let most = most.and_then(|mb| u32::try_from(mb).ok());
        let most = most.unwrap_or(u32::MAX >> 4).min(u32::MAX >> 4);
        Self {
            room: Arc::new(Semaphore::new(most as usize)),
            most,
            copies: Held::default(),
        }
    }

    /// A project whose copy may go when another needs the room.
    pub(super) fn knows(&self, state: &Arc<Mutex<State>>) {
        let mut copies = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        copies.retain(|one| one.strong_count() > 0);
        copies.push(Arc::downgrade(state));
    }

    /// Room for `bytes`, or for one alone where the disk is smaller; the copies used longest ago go.
    pub(super) async fn take(&self, bytes: u64) -> Result<OwnedSemaphorePermit, BlokError> {
        let mb = in_mb(bytes).min(self.most);
        let room = async {
            loop {
                if let Ok(room) = Arc::clone(&self.room).try_acquire_many_owned(mb) {
                    return room;
                }
                if !self.drop_oldest() {
                    tokio::time::sleep(AGAIN).await;
                }
            }
        };
        tokio::time::timeout(WAITS, room).await.map_err(|_| {
            let why = "The Studio is busy with other projects. Try again in a moment.";
            refuse("studio_busy", ErrorCategory::RateLimit, why.to_owned()).with_http_status(503)
        })
    }

    /// Whether there was a copy nobody was working on.
    fn drop_oldest(&self) -> bool {
        let copies = self
            .copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // One being worked on is locked, and stays.
        let idle = copies.iter().filter_map(|one| {
            let state = one.upgrade()?.try_lock_owned().ok()?;
            Some((state.copy.as_ref()?.used, state))
        });
        let oldest = idle.min_by_key(|(used, _)| *used);
        oldest.is_some_and(|(_, mut state)| state.copy.take().is_some())
    }
}

const FOLDER: &str = "blok-studio-";
/// Held while its folder is in use: the system lets go of it when the process dies.
const LOCK: &str = "lock";

/// The folder of a copy, which goes with it.
pub(super) struct Folder {
    _lock: File,
    pub at: tempfile::TempDir,
}

impl Folder {
    pub(super) fn new() -> io::Result<Self> {
        let at = tempfile::Builder::new().prefix(FOLDER).tempdir()?;
        let new = at.path().join("new");
        let lock = File::create(&new)?;
        lock.lock()?;
        // Nobody finds it before it is held.
        std::fs::rename(new, at.path().join(LOCK))?;
        Ok(Self { _lock: lock, at })
    }
}

/// Removes the copies of a Studio that was killed.
fn remove_left(from: &std::path::Path) {
    let all = std::fs::read_dir(from).into_iter().flatten().flatten();
    for one in all.filter(|one| one.file_name().to_string_lossy().starts_with(FOLDER)) {
        if !one.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(lock) = File::open(one.path().join(LOCK)) else {
            continue;
        };
        if lock.try_lock().is_ok() {
            // What stays only takes room.
            let _ = std::fs::remove_dir_all(one.path());
        }
    }
}

fn in_mb(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(MB)).unwrap_or(u32::MAX)
}

/// Gives back what `room` has over `bytes`.
pub(super) fn keep_only(room: &mut OwnedSemaphorePermit, bytes: u64) {
    let over = room.num_permits().saturating_sub(in_mb(bytes) as usize);
    drop(room.split(over));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{BLOCK, Blocks, Disk, FOLDER, Folder, MB, keep_only, remove_left};

    #[test]
    fn only_what_a_dead_studio_left_is_removed() {
        let live = Folder::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let (left, others) = (format!("{FOLDER}left"), format!("{FOLDER}others"));
        for folder in [&left, &others] {
            std::fs::create_dir(temp.path().join(folder)).unwrap();
        }
        std::fs::write(temp.path().join(&left).join("lock"), "").unwrap();
        remove_left(temp.path());
        assert!(!temp.path().join(left).exists());
        assert!(temp.path().join(others).exists());
        remove_left(live.at.path().parent().unwrap());
        assert!(live.at.path().exists());
    }

    #[test]
    fn a_small_file_takes_a_block_and_so_does_its_folder() {
        let mut blocks = Blocks::default();
        blocks.add("blok.json", 1);
        assert_eq!(blocks.bytes, BLOCK);
        blocks.add("a/b/c.json", 5000);
        assert_eq!(blocks.bytes, 5 * BLOCK);
        blocks.add("a/b/d.json", 0);
        assert_eq!(blocks.bytes, 6 * BLOCK);
        blocks.add("a/e/d.json", 1);
        assert_eq!(blocks.bytes, 8 * BLOCK);
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_in_use_is_waited_for_and_then_it_says_it_is_busy() {
        let disk = Disk::new(Some(400 * MB));
        let mut one = disk.take(900 * MB).await.unwrap();
        assert_eq!(
            one.num_permits(),
            300,
            "larger than the disk, it goes alone"
        );
        assert_eq!(disk.take(MB).await.unwrap_err().code, "studio_busy");
        keep_only(&mut one, 100 * MB);
        let _two = disk.take(200 * MB).await.unwrap();
        assert!(disk.take(MB).await.is_err());
        drop(one);
        assert!(disk.take(100 * MB).await.is_ok());
    }
}
