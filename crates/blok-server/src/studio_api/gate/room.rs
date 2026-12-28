//! The memory of a Studio of many projects (BLOK-599): one half for what is open, the other for
//! what is being opened and read. Work that does not fit waits, so that however many projects are
//! heavy at once, the process stays under what its container gives it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const MB: u64 = 1024 * 1024;
/// What the process takes with nothing open.
const ITSELF: u64 = 64 * MB;
/// The most a request takes while it is answered: a statement ends before its answers take 48 MB,
/// and the text for the browser is made beside them.
const A_READ: u64 = 80 * MB;
/// Requests of one person at once, until their answers are sent; the next ones wait.
const OF_A_PERSON: usize = 4;
/// Projects one person opens at once.
const OPENINGS: usize = 2;
/// And everybody: each may wait for its room with 40 MB of text, which only the quarter of the
/// process that is left alone counts.
const OPENINGS_OF_ALL: usize = 3;
/// A page waits this long for its turn, and then says that the Studio is busy.
const TURN: Duration = Duration::from_secs(10);

/// The room there is; without a number, as much as is asked for.
#[derive(Debug)]
pub struct Room {
    projects: Option<u64>,
    /// In MB.
    work: Arc<Semaphore>,
    most: u32,
    openings: Arc<Semaphore>,
    people: Mutex<BTreeMap<String, Weak<Person>>>,
}

/// What one person may have at once (BLOK-734).
#[derive(Debug)]
struct Person {
    slots: Arc<Semaphore>,
    openings: Arc<Semaphore>,
    /// In MB: half of the room, however many requests and projects the person has.
    share: Arc<Semaphore>,
}

/// Memory somebody has to work in, free again once this is dropped.
#[derive(Debug)]
pub struct Held {
    _share: OwnedSemaphorePermit,
    _work: OwnedSemaphorePermit,
    _of: Arc<Person>,
}

/// One of the places a person has, and who it is of: they are one person as long as one is held.
#[derive(Debug)]
pub(super) struct Slot {
    _place: OwnedSemaphorePermit,
    of: Arc<Person>,
}

/// A request's turn; the memory is free again once the answer is made.
pub(super) struct Turn {
    /// Kept until the answer is sent: one who reads slowly holds their own requests alone.
    pub slot: Slot,
    _holds: (Option<OwnedSemaphorePermit>, Held),
}

impl Turn {
    /// Gives the memory back before the answer is made, and keeps the person's place.
    pub fn only_the_slot(self) -> Slot {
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
            openings: Arc::new(Semaphore::new(OPENINGS_OF_ALL)),
            people: Mutex::default(),
        }
    }

    /// What the open projects may take together, in bytes.
    #[must_use]
    pub const fn projects(&self) -> Option<u64> {
        self.projects
    }

    /// A place for `person` to open a project.
    pub async fn opening(&self, person: &str) -> Option<Opening<'_>> {
        let of = self.person(person);
        let place = Arc::clone(&of.openings).acquire_owned().await.ok()?;
        let one = Arc::clone(&self.openings).acquire_owned().await.ok()?;
        let slot = Slot { _place: place, of };
        Some(Opening {
            room: self,
            slot,
            _one: one,
        })
    }

    /// Waits for `bytes` for `person` to work in: for their own share first, so that who has much
    /// going on waits for themselves and not before the others.
    pub(in crate::studio_api) async fn work(&self, person: &str, bytes: u64) -> Option<Held> {
        self.hold(self.person(person), bytes).await
    }

    async fn hold(&self, of: Arc<Person>, bytes: u64) -> Option<Held> {
        let mb = u32::try_from(bytes.div_ceil(MB)).unwrap_or(u32::MAX);
        let mine = mb.min(self.share());
        // One that is larger than a share has it whole, and leaves the others room for a read.
        let read = u32::try_from(A_READ / MB).unwrap_or(u32::MAX);
        let most = self.most.saturating_sub(read).max(read.min(self.most));
        let share = Arc::clone(&of.share).acquire_many_owned(mine).await.ok()?;
        let work = Arc::clone(&self.work);
        let work = work.acquire_many_owned(mb.min(most)).await.ok()?;
        Some(Held {
            _share: share,
            _work: work,
            _of: of,
        })
    }

    const fn share(&self) -> u32 {
        self.most.div_ceil(2)
    }

    /// The turn of a request of `person` that takes `more` than one that only reads, and also waits
    /// for its project's own `reads`; `None` when it did not come in time.
    pub(super) async fn turn(
        &self,
        person: &str,
        reads: Option<&Arc<Semaphore>>,
        more: u64,
    ) -> Option<Turn> {
        let of = self.person(person);
        let turn = async {
            let place = Arc::clone(&of.slots).acquire_owned().await.ok()?;
            let read = match reads {
                Some(reads) => Some(Arc::clone(reads).acquire_owned().await.ok()?),
                None => None,
            };
            let work = self
                .hold(Arc::clone(&of), A_READ.saturating_add(more))
                .await?;
            Some(Turn {
                slot: Slot { _place: place, of },
                _holds: (read, work),
            })
        };
        tokio::time::timeout(TURN, turn).await.ok().flatten()
    }

    fn person(&self, name: &str) -> Arc<Person> {
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(person) = people.get(name).and_then(Weak::upgrade) {
            return person;
        }
        people.retain(|_, person| person.strong_count() > 0);
        let person = Arc::new(Person {
            slots: Arc::new(Semaphore::new(OF_A_PERSON)),
            openings: Arc::new(Semaphore::new(OPENINGS)),
            share: Arc::new(Semaphore::new(self.share() as usize)),
        });
        people.insert(name.to_owned(), Arc::downgrade(&person));
        person
    }
}

/// The opening of one project, which holds no memory of its own.
#[derive(Debug)]
pub struct Opening<'a> {
    room: &'a Room,
    slot: Slot,
    _one: OwnedSemaphorePermit,
}

impl Opening<'_> {
    /// Waits for the room of what a statement answers.
    pub async fn to_ask(&self) -> Option<Held> {
        self.to_work(A_READ).await
    }

    /// Waits for `bytes` to work in. Never wait for a customer's database with more than
    /// [`Self::to_ask`] gives: it says how much this is.
    pub async fn to_work(&self, bytes: u64) -> Option<Held> {
        self.room.hold(Arc::clone(&self.slot.of), bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn waits(turn: impl Future<Output = Option<Turn>>) -> bool {
        let soon = Duration::from_millis(50);
        tokio::time::timeout(soon, turn).await.is_err()
    }

    #[tokio::test]
    async fn what_does_not_fit_waits() {
        // 320 MB to work in: four requests, two of each person.
        let room = Room::new(Some(1024 * MB));
        assert_eq!(room.projects(), Some(384 * MB));
        let mut turns = Vec::new();
        for person in ["ana", "ana", "bia", "bia"] {
            turns.push(room.turn(person, None, 0).await.unwrap());
        }
        assert!(waits(room.turn("carla", None, 0)).await, "no memory");
        // The answers are made, and none is sent yet.
        let mut slots: Vec<_> = turns.into_iter().map(|turn| turn.slot).collect();
        assert!(!waits(room.turn("carla", None, 0)).await);
        for _ in 0..2 {
            slots.push(room.turn("ana", None, 0).await.unwrap().slot);
        }
        assert!(waits(room.turn("ana", None, 0)).await, "no slot");
        slots.pop();
        assert!(!waits(room.turn("ana", None, 0)).await);
    }

    #[tokio::test]
    async fn one_person_leaves_room_for_the_others() {
        let room = Room::new(Some(1024 * MB));
        let first = room.turn("ana", None, 0).await.unwrap();
        let second = room.turn("ana", None, 0).await.unwrap();
        assert!(waits(room.turn("ana", None, 0)).await, "half is taken");
        let opening = room.opening("ana").await.unwrap();
        let soon = Duration::from_millis(50);
        let opens = tokio::time::timeout(soon, opening.to_ask()).await;
        assert!(opens.is_err(), "opening counts too");
        assert!(!waits(room.turn("bia", None, 0)).await);
        drop((first, second));
        // One larger than a share still goes, and alone.
        let large = room.turn("ana", None, 900 * MB).await.unwrap();
        assert!(waits(room.turn("ana", None, 0)).await);
        assert!(!waits(room.turn("bia", None, 0)).await);
        drop(large);
        let _other = room.opening("ana").await.unwrap();
        let third = tokio::time::timeout(soon, room.opening("ana")).await;
        assert!(third.is_err(), "two at once");
    }

    #[tokio::test]
    async fn a_small_process_answers_one_at_a_time() {
        let room = Room::new(Some(MB));
        let all = room.work("ana", 360 * MB).await;
        assert!(all.is_some() && room.work.available_permits() == 0);
    }
}
