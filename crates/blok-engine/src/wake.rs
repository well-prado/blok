//! Push wake-ups (CLOUD-36, P0-13): instead of only polling every `--poll-ms`, the run claimer and
//! the queue workers also wake as soon as work arrives. In this process: a signal sent through
//! [`crate::Engine::signal`], a job `queue/enqueue@1` or the dispatch store puts on a queue. Across
//! replicas on Postgres: the host's triggers `NOTIFY blok_wake` (`runs` or `queue`) when a run falls
//! due or a job is queued, and `blokctl serve` hands what it hears to [`wakeups`]. A wake-up is a
//! hint, never the source of truth: the loops still poll, and a claim that finds nothing waits again.

use std::sync::LazyLock;

use tokio::sync::watch;

/// The two kinds of work a wake-up announces.
#[derive(Debug)]
pub struct Wakeups {
    runs: watch::Sender<u64>,
    queues: watch::Sender<u64>,
    /// A record was appended to a stream (CLOUD-8).
    streams: watch::Sender<u64>,
    /// `BLOK_PUSH_WAKE=0` turns wake-ups off (the loops only poll), to measure the difference.
    on: bool,
}

impl Wakeups {
    fn new() -> Self {
        Self {
            runs: watch::Sender::new(0),
            queues: watch::Sender::new(0),
            streams: watch::Sender::new(0),
            on: std::env::var("BLOK_PUSH_WAKE").map_or(true, |v| v.trim() != "0"),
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

    /// A job may be waiting on a queue.
    pub fn wake_queues(&self) {
        if self.on {
            self.queues.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// A record may be waiting on a stream.
    pub fn wake_streams(&self) {
        if self.on {
            self.streams.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// What a `NOTIFY blok_wake` payload names: `runs`, `queue` or `streams` (anything else
    /// wakes all of them).
    pub fn wake(&self, topic: &str) {
        match topic {
            "runs" => self.wake_runs(),
            "queue" => self.wake_queues(),
            "streams" => self.wake_streams(),
            _ => {
                self.wake_runs();
                self.wake_queues();
                self.wake_streams();
            }
        }
    }

    /// Changes each time a run may be due; `changed()` on it returns at the next wake-up.
    pub fn runs(&self) -> watch::Receiver<u64> {
        self.runs.subscribe()
    }

    /// Changes each time a job may be waiting.
    pub fn queues(&self) -> watch::Receiver<u64> {
        self.queues.subscribe()
    }

    /// Changes each time a record may be waiting on a stream.
    pub fn streams(&self) -> watch::Receiver<u64> {
        self.streams.subscribe()
    }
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
        let queues = w.queues();
        w.wake("runs");
        assert!(runs.has_changed().unwrap_or(false));
        assert!(!queues.has_changed().unwrap_or(true));
        runs.changed().await.ok();
        w.wake("queue");
        assert!(queues.has_changed().unwrap_or(false));
        w.wake("both");
        assert!(runs.has_changed().unwrap_or(false));
    }
}
