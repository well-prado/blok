//! Push wake-ups (CLOUD-36, P0-13): instead of only polling every `--poll-ms`, the run claimer and
//! the queue workers also wake as soon as work arrives. In this process: a signal sent through
//! [`crate::Engine::signal`], a job `queue/enqueue@1` or the dispatch store puts on a queue. Across
//! replicas on Postgres: the host's triggers `NOTIFY blok_wake` (`runs` or `queue`) when a run falls
//! due or a job is queued, and `blokctl serve` hands what it hears to [`wakeups`]. A wake-up is a
//! hint, never the source of truth: the loops still poll, and a claim that finds nothing waits again.
//!
//! A job wakes only the workers of its own queue (BLOK-392): the announcement names the queue, and
//! the process that queued the job, which woke its own workers at the commit, ignores it.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::watch;

/// The two kinds of work a wake-up announces.
#[derive(Debug)]
pub struct Wakeups {
    runs: watch::Sender<u64>,
    /// The queues this process works on, by name.
    queues: Mutex<BTreeMap<String, watch::Sender<u64>>>,
    /// A record was appended to a stream (CLOUD-8).
    streams: watch::Sender<u64>,
    /// Studio asked something of the app (BLOK-453).
    studio: watch::Sender<u64>,
    /// `BLOK_PUSH_WAKE=0` turns wake-ups off (the loops only poll), to measure the difference.
    on: bool,
    /// Tells this process's announcements from the other replicas'.
    origin: String,
}

/// The longest name a `NOTIFY` (at most 8,000 bytes) carries for sure.
const MAX_NAME: usize = 7_000;

impl Wakeups {
    fn new() -> Self {
        Self {
            runs: watch::Sender::new(0),
            queues: Mutex::default(),
            streams: watch::Sender::new(0),
            studio: watch::Sender::new(0),
            on: std::env::var("BLOK_PUSH_WAKE").map_or(true, |v| v.trim() != "0"),
            origin: origin(),
        }
    }

    /// Whether wake-ups are on in this process (`BLOK_PUSH_WAKE` is not `0`).
    pub fn enabled(&self) -> bool {
        self.on
    }

    /// A durable run may be due now (signalled, or suspended with a target already past).
    pub fn wake_runs(&self) {
        if self.on {
            self.runs.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// A job may be waiting on any queue.
    pub fn wake_queues(&self) {
        if self.on {
            let queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
            queues.values().for_each(bump);
        }
    }

    /// A job may be waiting on `queue`.
    pub fn wake_queue(&self, queue: &str) {
        if self.on {
            let queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
            queues.get(queue).into_iter().for_each(bump);
        }
    }

    /// What this process sends the other replicas for a job on `queue`. One of an older BLOK, which
    /// does not know the form, wakes everything.
    pub fn queue_topic(&self, queue: &str) -> String {
        if queue.len() > MAX_NAME {
            return "queue".to_owned();
        }
        format!("queue:{}:{queue}", self.origin)
    }

    /// A record may be waiting on a stream.
    pub fn wake_streams(&self) {
        if self.on {
            self.streams.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// A Studio in a process of its own may have asked something.
    pub fn wake_studio(&self) {
        if self.on {
            bump(&self.studio);
        }
    }

    /// What a `NOTIFY blok_wake` payload names: `runs`, `queue`, one queue
    /// ([`Self::queue_topic`]), `streams` or `studio` (anything else wakes all of them).
    pub fn wake(&self, topic: &str) {
        let one = topic
            .strip_prefix("queue:")
            .and_then(|rest| rest.split_once(':'));
        if let Some((origin, queue)) = one {
            // This process woke its own workers when it committed the job.
            if origin != self.origin {
                self.wake_queue(queue);
            }
            return;
        }
        match topic {
            "runs" => self.wake_runs(),
            "queue" => self.wake_queues(),
            "streams" => self.wake_streams(),
            "studio" => self.wake_studio(),
            _ => {
                self.wake_runs();
                self.wake_queues();
                self.wake_streams();
                self.wake_studio();
            }
        }
    }

    /// Changes each time a run may be due; `changed()` on it returns at the next wake-up.
    pub fn runs(&self) -> watch::Receiver<u64> {
        self.runs.subscribe()
    }

    /// Changes each time a job may be waiting on `queue`.
    pub fn queue(&self, queue: &str) -> watch::Receiver<u64> {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        let sender = queues
            .entry(queue.to_owned())
            .or_insert_with(|| watch::Sender::new(0));
        sender.subscribe()
    }

    /// Changes each time a record may be waiting on a stream.
    pub fn streams(&self) -> watch::Receiver<u64> {
        self.streams.subscribe()
    }

    /// Changes each time Studio may have asked something of the app.
    pub fn studio(&self) -> watch::Receiver<u64> {
        self.studio.subscribe()
    }
}

fn bump(sender: &watch::Sender<u64>) {
    sender.send_modify(|n| *n = n.wrapping_add(1));
}

/// Two containers may share a process id, never the nanosecond they started in as well.
fn origin() -> String {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let nanos = since.map_or(0, |d| d.as_nanos());
    format!("{:x}-{nanos:x}", std::process::id())
}

static WAKEUPS: LazyLock<Wakeups> = LazyLock::new(Wakeups::new);

/// This process's wake-ups: every engine, store and worker loop of the process shares them.
pub fn wakeups() -> &'static Wakeups {
    &WAKEUPS
}

/// The `LISTEN`/`NOTIFY` channel the host's Postgres triggers send wake-ups on.
pub const WAKE_CHANNEL: &str = "blok_wake";

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_wake_reaches_a_receiver_subscribed_before_it() {
        let w = Wakeups {
            on: true,
            ..Wakeups::new()
        };
        let mut runs = w.runs();
        let queues = w.queue("mail");
        w.wake("runs");
        assert!(runs.has_changed().unwrap_or(false));
        assert!(!queues.has_changed().unwrap_or(true));
        runs.changed().await.ok();
        w.wake("queue");
        assert!(queues.has_changed().unwrap_or(false));
        w.wake("both");
        assert!(runs.has_changed().unwrap_or(false));
    }

    #[tokio::test]
    async fn a_job_wakes_only_its_own_queue() {
        let on = || Wakeups {
            on: true,
            ..Wakeups::new()
        };
        let (here, there) = (on(), on());
        let mail = here.queue("a:mail");
        let other = here.queue("other");
        let seen = |r: &watch::Receiver<u64>| r.has_changed().unwrap_or(false);
        here.wake(&here.queue_topic("a:mail"));
        assert!(!seen(&mail), "woken twice by its own job");
        here.wake(&there.queue_topic("a:mail"));
        assert!(seen(&mail) && !seen(&other));
        here.wake("queue");
        assert!(seen(&other), "an older replica names no queue");
        assert_eq!(here.queue_topic(&"x".repeat(9_000)), "queue");
    }
}
