//! A database left alone while the app has nothing to do (BLOK-480, ADR 0078): some hosts (Neon)
//! suspend a Postgres nobody asks anything of for a few minutes, and bill it by the time it runs.
//!
//! - *Use* is any statement but a background look for work ([`Rest::looking`]). The store counts it
//!   where a connection is taken, so nothing that writes work can be missed.
//! - The process *rests* once its host finds it unused for a while, with nothing under way and
//!   nothing falling due soon ([`Rest::begin`]). Loops that ask the database every so often wait in
//!   [`Rest::pause`], and `LISTEN` connections the database drops stay closed.
//! - The first use ends it, and so does the host, before the next work it knows of falls due.
//!
//! A host starts no rest unless it is the only one on its database: with its `LISTEN` gone it
//! would not hear of another's work. A server of routes that tells the workers of its own work is the
//! exception (BLOK-682): it *shares* the database, and what others may change there it asks again.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};

tokio::task_local! {
    static LOOKING: ();
}

const NEVER: u64 = u64::MAX;

/// How long after a rest a connection may still turn out to have ended in it: a database that
/// slept answers the old one only once it is awake.
const LOSS_FOLLOWS: Duration = Duration::from_mins(1);

/// Whether this process leaves its database alone, and when it last used it.
#[derive(Debug)]
pub struct Rest {
    resting: watch::Sender<bool>,
    uses: AtomicU64,
    since: Instant,
    /// Milliseconds after `since`.
    last_use: AtomicU64,
    /// When the last rest ended, in milliseconds after `since`; [`NEVER`] without one.
    ended: AtomicU64,
    /// Holds a permit from the first use nobody waited for.
    heard: Notify,
    shared: AtomicBool,
}

impl Default for Rest {
    fn default() -> Self {
        Self {
            resting: watch::Sender::new(false),
            uses: AtomicU64::new(0),
            since: Instant::now(),
            last_use: AtomicU64::new(0),
            ended: AtomicU64::new(NEVER),
            heard: Notify::new(),
            shared: AtomicBool::new(false),
        }
    }
}

impl Rest {
    /// Runs a look for work that may find none: its statements do not count as use, those of tasks
    /// it spawns do.
    pub async fn looking<T>(&self, look: impl Future<Output = T>) -> T {
        LOOKING.scope((), look).await
    }

    /// The database is about to be used: ends a rest, unless this is a background look.
    pub fn used(&self) {
        if LOOKING.try_with(|()| ()).is_err() {
            self.wake();
        }
    }

    /// Ends a rest and starts the count of the next one over.
    pub fn wake(&self) {
        let now = self.now_ms();
        self.last_use.store(now, Ordering::Relaxed);
        // Counted before `resting` is read, as `begin` sets it before it reads the count: one of
        // the two sees the other.
        self.uses.fetch_add(1, Ordering::SeqCst);
        if *self.resting.borrow() {
            // Before the rest is over for its readers: a loss they notice then is explained.
            self.ended.store(now, Ordering::SeqCst);
            self.resting.send_replace(false);
        }
        self.heard.notify_one();
    }

    /// Returns at the next use, or at once when there was one since it last returned. For one
    /// waiter: a server that tells the workers elsewhere that the database is in use.
    pub async fn next_use(&self) {
        self.heard.notified().await;
    }

    /// Says that the workers of this database are elsewhere and are told of what is done here.
    pub fn share(&self) {
        self.shared.store(true, Ordering::Relaxed);
    }

    /// Whether others may use the database while this process rests ([`Self::share`]).
    pub fn is_shared(&self) -> bool {
        self.shared.load(Ordering::Relaxed)
    }

    /// How many uses there have been, for [`Self::begin`].
    pub fn uses(&self) -> u64 {
        self.uses.load(Ordering::SeqCst)
    }

    /// How long ago the last use was.
    pub fn unused_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_use.load(Ordering::Relaxed));
        self.since.elapsed().saturating_sub(last)
    }

    /// Starts a rest, unless the database was used since [`Self::uses`] answered `seen`.
    pub fn begin(&self, seen: u64) -> bool {
        self.resting.send_replace(true);
        let unused = self.uses() == seen;
        if !unused {
            self.resting.send_replace(false);
        }
        unused
    }

    pub fn is_resting(&self) -> bool {
        *self.resting.borrow()
    }

    /// Whether a connection lost now is no news: the database ended it in a rest, this one or one
    /// that ended moments ago (BLOK-604).
    pub fn explains_a_loss(&self) -> bool {
        self.ended_within(LOSS_FOLLOWS)
    }

    fn ended_within(&self, window: Duration) -> bool {
        if self.is_resting() {
            return true;
        }
        let ended = self.ended.load(Ordering::SeqCst);
        let ago = Duration::from_millis(self.now_ms().saturating_sub(ended));
        ended != NEVER && ago < window
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(NEVER)
    }

    /// Returns once the process does not rest.
    pub async fn over(&self) {
        // The sender lives as long as `self`: the wait cannot fail.
        let _ = self.resting.subscribe().wait_for(|resting| !resting).await;
    }

    /// The wait between two looks: `period`, and as long as a rest lasts.
    pub async fn pause(&self, period: Duration) {
        tokio::time::sleep(period).await;
        self.over().await;
    }
}

static REST: LazyLock<Rest> = LazyLock::new(Rest::default);

/// This process's rests: its engines, stores and worker loops share them.
pub fn rest() -> &'static Rest {
    &REST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_look_is_not_a_use_and_what_it_spawns_is() {
        let r = Rest::default();
        let seen = r.uses();
        r.looking(async { r.used() }).await;
        assert_eq!(r.uses(), seen);
        r.looking(async {
            tokio::spawn(async { rest().used() }).await.ok();
        })
        .await;
        assert!(rest().uses() > 0);
        r.used();
        assert_eq!(r.uses(), seen + 1);
    }

    #[test]
    fn a_use_since_the_look_refuses_the_rest() {
        let r = Rest::default();
        let seen = r.uses();
        r.used();
        assert!(!r.begin(seen));
        assert!(!r.is_resting());
        assert!(r.begin(r.uses()));
        r.used();
        assert!(!r.is_resting(), "a use ends it");
    }

    #[test]
    fn a_rest_explains_a_loss_until_moments_after_it() {
        let r = Rest::default();
        r.used();
        assert!(!r.explains_a_loss(), "it never rested");
        assert!(r.begin(r.uses()));
        assert!(r.explains_a_loss());
        r.used();
        assert!(!r.is_resting() && r.explains_a_loss());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!r.ended_within(Duration::from_millis(5)));
    }

    #[tokio::test]
    async fn uses_nobody_waited_for_are_heard_once() {
        let r = Rest::default();
        r.used();
        r.used();
        let wait = |r| tokio::time::timeout(Duration::from_millis(20), Rest::next_use(r));
        assert!(wait(&r).await.is_ok());
        assert!(wait(&r).await.is_err(), "heard twice");
        r.looking(async { r.used() }).await;
        assert!(wait(&r).await.is_err(), "a look is no use");
    }

    #[tokio::test]
    async fn a_pause_lasts_as_long_as_the_rest() {
        let r = std::sync::Arc::new(Rest::default());
        assert!(r.begin(r.uses()));
        let paused = tokio::spawn({
            let r = std::sync::Arc::clone(&r);
            async move { r.pause(Duration::from_millis(1)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!paused.is_finished());
        r.used();
        let ended = tokio::time::timeout(Duration::from_secs(5), paused).await;
        assert!(ended.is_ok());
    }
}
