//! The memory of a Studio of many projects (BLOK-599): one half for what is open, the other for
//! what is being opened and read. Work that does not fit waits, so that however many projects are
//! heavy at once, the process stays under what its container gives it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};

const MB: u64 = 1024 * 1024;
/// What the process takes with nothing open.
const ITSELF: u64 = 64 * MB;
/// The most a request takes while it is answered: a statement ends before its answers take 48 MB,
/// and the text for the browser is made beside them.
const A_READ: u64 = 80 * MB;
/// Requests of one person at once, until their answers are sent; the next ones wait.
const OF_A_PERSON: usize = 4;
/// A page waits this long for its turn, and then says that the Studio is busy.
const TURN: Duration = Duration::from_secs(10);

/// The room there is; without a number, as much as is asked for.
#[derive(Debug)]
pub struct Room {
    projects: Option<u64>,
    /// In MB.
    work: Arc<Semaphore>,
    most: u32,
    people: Mutex<BTreeMap<String, Weak<Semaphore>>>,
}

/// A request's turn; the memory is free again once the answer is made.
pub(super) struct Turn<'a> {
    /// Kept until the answer is sent: one who reads slowly holds their own requests alone.
    pub slot: OwnedSemaphorePermit,
    _holds: (Option<SemaphorePermit<'a>>, OwnedSemaphorePermit),
}

impl Turn<'_> {
    /// Gives the memory back before the answer is made, and keeps the person's place.
    pub fn only_the_slot(self) -> OwnedSemaphorePermit {
        self.slot
    }
}

impl Room {
    /// Of a process that has `memory` bytes, a quarter of which is left alone: what is freed does not
    /// go back to the system at once.
    #[must_use]
    pub fn new(memory: Option<u64>) -> Self {
        let memory = memory.map(|all| all / 4 * 3);
        let work = memory.map(|all| ((all / 2).saturating_sub(ITSELF) / MB).max(1));
        let most = work.and_then(|mb| u32::try_from(mb).ok());
        let most = most.unwrap_or(u32::MAX >> 4);
        Self {
            projects: memory.map(|all| all / 2),
            work: Arc::new(Semaphore::new(most as usize)),
            most,
            people: Mutex::default(),
        }
    }

    /// What the open projects may take together, in bytes.
    #[must_use]
    pub const fn projects(&self) -> Option<u64> {
        self.projects
    }

    /// Waits for `bytes` to work in, which are free again when what it gives is dropped.
    pub async fn work(&self, bytes: u64) -> Option<OwnedSemaphorePermit> {
        let mb = u32::try_from(bytes.div_ceil(MB)).unwrap_or(u32::MAX);
        let work = Arc::clone(&self.work);
        work.acquire_many_owned(mb.min(self.most)).await.ok()
    }

    /// The turn of a request of `person` that takes `more` than one that only reads, and also waits
    /// for its project's own `reads`; `None` when it did not come in time.
    pub(super) async fn turn<'a>(
        &'a self,
        person: &str,
        reads: Option<&'a Semaphore>,
        more: u64,
    ) -> Option<Turn<'a>> {
        let slots = self.slots(person);
        let turn = async {
            let slot = slots.acquire_owned().await.ok()?;
            let read = match reads {
                Some(reads) => Some(reads.acquire().await.ok()?),
                None => None,
            };
            let work = self.work(A_READ.saturating_add(more)).await?;
            Some(Turn {
                slot,
                _holds: (read, work),
            })
        };
        tokio::time::timeout(TURN, turn).await.ok().flatten()
    }

    fn slots(&self, person: &str) -> Arc<Semaphore> {
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slots) = people.get(person).and_then(Weak::upgrade) {
            return slots;
        }
        people.retain(|_, slots| slots.strong_count() > 0);
        let slots = Arc::new(Semaphore::new(OF_A_PERSON));
        people.insert(person.to_owned(), Arc::downgrade(&slots));
        slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn waits(turn: impl Future<Output = Option<Turn<'_>>>) -> bool {
        let soon = Duration::from_millis(50);
        tokio::time::timeout(soon, turn).await.is_err()
    }

    #[tokio::test]
    async fn what_does_not_fit_waits() {
        // 320 MB to work in: four requests.
        let room = Room::new(Some(1024 * MB));
        assert_eq!(room.projects(), Some(384 * MB));
        let mut turns = Vec::new();
        for _ in 0..4 {
            turns.push(room.turn("ana", None, 0).await.unwrap());
        }
        assert!(waits(room.turn("bia", None, 0)).await, "no memory");
        // The answers are made, and none is sent yet.
        let mut slots: Vec<_> = turns.into_iter().map(|turn| turn.slot).collect();
        assert!(!waits(room.turn("bia", None, 0)).await);
        assert!(waits(room.turn("ana", None, 0)).await, "no slot");
        slots.pop();
        assert!(!waits(room.turn("ana", None, 0)).await);
        let _one = room.turn("bia", None, 200 * MB).await.unwrap();
        assert!(waits(room.turn("bia", None, 0)).await, "it took more");
    }

    #[tokio::test]
    async fn work_larger_than_the_room_goes_alone() {
        let room = Room::new(Some(MB));
        let all = room.work(360 * MB).await;
        assert!(all.is_some() && room.work.available_permits() == 0);
    }
}
