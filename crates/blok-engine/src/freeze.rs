//! A process that is frozen and restored (BLOK-241, ADR 0057): a host snapshots its memory while
//! the app is idle (gVisor, a microVM) or stops it in place (the cgroup freezer, `SIGSTOP`), and
//! brings it back when work arrives. While it is away the other side closes its connections, its
//! leases run out and other replicas write, and nothing inside the process is told.
//!
//! - A *thaw* is noticed by the wall clock: [`Freeze::beat`] runs twice a second, so a longer gap
//!   means the process was away. It is checked on demand too (each request, connection and claim),
//!   so the first request after a restore is not served before the thaw is known.
//! - A thaw taken for one that did not happen (a starved process, a corrected clock) costs new
//!   connections and an empty cache, never correctness.
//! - [`Freeze::try_freeze`] prepares a freeze: only with no work in flight, and from then on
//!   background work waits. A request, or any work that starts, ends it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use tokio::sync::watch;

/// How often a server calls [`Freeze::beat`].
pub const BEAT_EVERY: Duration = Duration::from_millis(500);
/// A gap this long between two beats means the process was frozen.
const GAP_MS: u64 = 3_000;
/// How long a claim that a thaw found under way may still take.
const CLAIM_GRACE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 5_000 });

/// What the process knows of its freezes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Phase {
    /// Prepared for a freeze: background work waits and connections are closed.
    pub frozen: bool,
    /// Grows by one at each thaw.
    pub thaws: u64,
}

#[derive(Debug, Default)]
struct Held {
    /// Requests, runs, claims and jobs under way.
    work: usize,
    /// Connections kept open for good (`LISTEN`).
    connections: usize,
}

/// The freezes of this process.
#[derive(Debug)]
pub struct Freeze {
    phase: watch::Sender<Phase>,
    held: Mutex<Held>,
    /// The wall clock at the last beat; 0 until a server beats, and no gap is noticed before.
    beat_ms: AtomicU64,
    /// Connections opened up to then are not used again.
    thawed_at: Mutex<Option<Instant>>,
    salt: AtomicU64,
}

/// Work under way: the process is not frozen until it is dropped.
#[derive(Debug)]
pub struct Work<'a>(&'a Freeze);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        let mut held = self.0.held();
        held.work = held.work.saturating_sub(1);
    }
}

/// A connection kept open for good, which its owner drops when a freeze is prepared.
#[derive(Debug)]
pub struct OpenConnection<'a>(&'a Freeze);

impl Drop for OpenConnection<'_> {
    fn drop(&mut self) {
        let mut held = self.0.held();
        held.connections = held.connections.saturating_sub(1);
    }
}

impl Default for Freeze {
    fn default() -> Self {
        Self {
            phase: watch::Sender::new(Phase::default()),
            held: Mutex::default(),
            beat_ms: AtomicU64::new(0),
            thawed_at: Mutex::default(),
            salt: AtomicU64::new(random()),
        }
    }
}

impl Freeze {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current phase.
    pub fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    /// Changes at each freeze prepared and each thaw.
    pub fn watch(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }

    /// How many thaws this process has seen, this very moment's included.
    pub fn thaws(&self) -> u64 {
        self.notice(wall_ms());
        self.phase().thaws
    }

    /// Random per process and per thaw: two processes restored from one snapshot mint ids apart.
    pub fn salt(&self) -> u64 {
        self.salt.load(Ordering::Acquire)
    }

    /// Whether a connection of this age was opened before the last thaw.
    pub fn is_stale(&self, age: Duration) -> bool {
        let thawed = *self
            .thawed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        thawed.is_some_and(|at| at.elapsed() <= age)
    }

    /// Called every [`BEAT_EVERY`] by a server.
    pub fn beat(&self) {
        let now = wall_ms();
        self.notice(now);
        self.beat_ms.store(now, Ordering::Release);
    }

    /// Thaws when the last beat is too long ago.
    fn notice(&self, now_ms: u64) {
        let last = self.beat_ms.load(Ordering::Acquire);
        if last == 0 || now_ms.saturating_sub(last) < GAP_MS {
            return;
        }
        // One caller of those that see this gap thaws; the others wait for it on `held`. The beat
        // moves last: who finds no gap any more must find the thaw counted (BLOK-320).
        let held = self.held();
        if self.beat_ms.load(Ordering::Acquire) == last {
            self.thaw_held(&held);
            self.beat_ms.store(now_ms, Ordering::Release);
        }
    }

    /// Ends a prepared freeze; does nothing without one.
    pub fn thaw(&self) {
        let held = self.held();
        if self.phase().frozen {
            self.thaw_held(&held);
        }
    }

    fn thaw_held(&self, _held: &MutexGuard<'_, Held>) {
        *self
            .thawed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        self.salt.store(random(), Ordering::Release);
        self.phase.send_modify(|phase| {
            phase.frozen = false;
            phase.thaws += 1;
        });
        crate::rest().wake();
        crate::wakeups().wake("");
    }

    /// Starts work now (a request, a run): it ends a prepared freeze.
    pub fn work(&self) -> Work<'_> {
        self.notice(wall_ms());
        let mut held = self.held();
        if self.phase().frozen {
            self.thaw_held(&held);
        }
        held.work += 1;
        Work(self)
    }

    /// Starts background work (a claim, a poll), once the process is not frozen.
    pub async fn background(&self) -> Work<'_> {
        loop {
            self.open().await;
            let mut held = self.held();
            if !self.phase().frozen {
                held.work += 1;
                return Work(self);
            }
        }
    }

    /// Returns once no freeze is prepared: a new connection waits here.
    pub async fn open(&self) {
        self.notice(wall_ms());
        if self.phase().frozen {
            let _ = self.watch().wait_for(|phase| !phase.frozen).await;
        }
    }

    /// Counts a connection that stays open for good.
    pub fn keep_open(&self) -> OpenConnection<'_> {
        self.held().connections += 1;
        OpenConnection(self)
    }

    /// Connections that stay open for good and are open now.
    pub fn open_connections(&self) -> usize {
        self.held().connections
    }

    /// Whether requests, runs or jobs are under way.
    pub fn is_busy(&self) -> bool {
        self.held().work > 0
    }

    /// Prepares a freeze when at most `own` pieces of work are under way (the caller's request);
    /// otherwise how many others are.
    pub fn try_freeze(&self, own: usize) -> Result<(), usize> {
        let held = self.held();
        let others = held.work.saturating_sub(own);
        if others > 0 {
            return Err(others);
        }
        self.phase.send_modify(|phase| phase.frozen = true);
        Ok(())
    }

    /// `claim`'s answer, or `None` when a thaw came while it waited for one and none arrived soon
    /// after: its connection may be gone without a word. What it claimed comes back when its
    /// lease runs out.
    pub async fn unless_lost<T>(&self, claim: impl Future<Output = T>) -> Option<T> {
        let before = self.phase().thaws;
        let mut phase = self.watch();
        let lost = async {
            let thawed = phase.wait_for(|phase| phase.thaws != before).await.is_ok();
            if !thawed {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(CLAIM_GRACE).await;
        };
        tokio::select! {
            biased;
            out = claim => Some(out),
            () = lost => None,
        }
    }
}

fn wall_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// From the operating system, which a restored process shares with no other; the clock if it
/// has none to give.
fn random() -> u64 {
    let mut bytes = [0_u8; 8];
    match SystemRandom::new().fill(&mut bytes) {
        Ok(()) => u64::from_le_bytes(bytes),
        Err(_) => wall_ms(),
    }
}

static FREEZE: LazyLock<Freeze> = LazyLock::new(Freeze::default);

/// This process's freezes: its engines, stores and worker loops share them.
pub fn freeze() -> &'static Freeze {
    &FREEZE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gap_between_beats_is_one_thaw() {
        let f = Freeze::default();
        assert_eq!(f.thaws(), 0, "nothing beats: no gap is noticed");
        f.beat();
        f.beat();
        assert_eq!(f.thaws(), 0);
        let salt = f.salt();
        f.beat_ms.store(wall_ms() - 60_000, Ordering::Release);
        assert_eq!((f.thaws(), f.thaws()), (1, 1));
        assert_ne!(f.salt(), salt);
        assert!(f.is_stale(Duration::from_secs(5)), "opened before it");
        std::thread::sleep(Duration::from_millis(5));
        assert!(!f.is_stale(Duration::ZERO), "opened after it");
    }

    #[test]
    fn whoever_asks_after_a_gap_finds_its_thaw() {
        let f = Freeze::default();
        let ready = std::sync::Barrier::new(4);
        let asks = || {
            let missed = (1..=2_000).filter(|round| {
                if ready.wait().is_leader() {
                    f.beat_ms.store(wall_ms() - 60_000, Ordering::Release);
                }
                ready.wait();
                f.thaws() != *round
            });
            missed.count()
        };
        let missed: usize = std::thread::scope(|threads| {
            let asking: Vec<_> = (0..4).map(|_| threads.spawn(asks)).collect();
            asking.into_iter().map(|one| one.join().unwrap()).sum()
        });
        assert_eq!(missed, 0);
    }

    #[test]
    fn a_clock_set_back_is_no_thaw() {
        let f = Freeze::default();
        f.beat_ms.store(wall_ms() + 60_000, Ordering::Release);
        assert_eq!(f.thaws(), 0);
        f.beat();
        assert_eq!(f.thaws(), 0);
    }

    #[test]
    fn work_under_way_refuses_a_freeze_and_new_work_ends_one() {
        let f = Freeze::default();
        let own = f.work();
        let run = f.work();
        assert_eq!(f.try_freeze(1), Err(1));
        assert!(!f.phase().frozen);
        drop(run);
        assert_eq!(f.try_freeze(1), Ok(()));
        assert!(f.phase().frozen);
        let request = f.work();
        assert_eq!(
            f.phase(),
            Phase {
                frozen: false,
                thaws: 1
            }
        );
        drop((own, request));
        assert_eq!(f.try_freeze(0), Ok(()));
    }

    #[tokio::test]
    async fn background_work_waits_for_the_thaw() {
        let f = Freeze::default();
        assert_eq!(f.try_freeze(0), Ok(()));
        let waited = tokio::time::timeout(Duration::from_millis(20), f.background()).await;
        assert!(waited.is_err());
        let (_work, ()) = tokio::join!(f.background(), async { f.thaw() });
        assert_eq!(f.try_freeze(0), Err(1));
    }

    #[tokio::test]
    async fn a_claim_lost_in_a_freeze_is_given_up_after_the_thaw() {
        let f = Freeze::default();
        assert_eq!(f.unless_lost(async { 7 }).await, Some(7));
        assert_eq!(f.try_freeze(0), Ok(()));
        let hung = f.unless_lost(std::future::pending::<()>());
        let (out, ()) = tokio::join!(hung, async { f.thaw() });
        assert_eq!(out, None);
    }
}
