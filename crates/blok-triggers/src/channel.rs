//! Runs a workflow when a channel speaks (`trigger.channel`, ADR 0069). One replica holds the
//! workflow by a lease, so a notice every replica hears starts one run. It runs once when it takes
//! the lease, for what was said while nobody held it, then at each notice and every so often.

use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, CODE_WORKFLOW_SUSPENDED, ChannelTrigger};
use blok_engine::{
    CODE_RUN_RETRYING, CallOptions, Clock, ConcurrencyLeaseStore, Engine, MadeUp, freeze,
};
use blok_http::live::{Heard, Listener, LiveHost};
use serde_json::json;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};

/// How long a replica that died keeps its channels.
const LEASE_MS: u64 = 15_000;
/// How often a replica that does not hold the workflow asks for it, at most.
const ASK_EVERY: Duration = Duration::from_secs(5);
/// Two runs of a busy channel start at least this far apart.
const GAP: Duration = Duration::from_millis(20);
const SCOPE: &str = "channel";

/// Runs one workflow for its channels.
pub struct ChannelWorker {
    engine: Arc<Engine>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    clock: Arc<dyn Clock>,
    workflow_id: String,
    trigger: ChannelTrigger,
    owner_id: String,
    lease_ms: u64,
}

impl std::fmt::Debug for ChannelWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelWorker")
            .field("workflow_id", &self.workflow_id)
            .field("owner_id", &self.owner_id)
            .finish_non_exhaustive()
    }
}

/// What ended a wait.
#[derive(PartialEq, Eq)]
enum Woke {
    /// A channel spoke, or it is time to run anyway.
    Run,
    Renew,
    Stop,
}

/// The lease, as this process last saw it.
struct Hold {
    renewed: Instant,
    /// The thaw it was renewed after: a frozen process may have lost it (BLOK-241).
    thaws: u64,
}

impl ChannelWorker {
    pub fn new(
        engine: Arc<Engine>,
        leases: Arc<dyn ConcurrencyLeaseStore>,
        (workflow_id, trigger): (impl Into<String>, ChannelTrigger),
        owner_id: impl Into<String>,
    ) -> Self {
        Self {
            clock: Arc::clone(engine.clock()),
            engine,
            leases,
            workflow_id: workflow_id.into(),
            trigger,
            owner_id: owner_id.into(),
            lease_ms: LEASE_MS,
        }
    }

    #[must_use]
    pub fn with_lease_ms(mut self, lease_ms: u64) -> Self {
        self.lease_ms = lease_ms.max(30);
        self
    }

    /// Runs the workflow until `shutdown`, then lets another replica take it.
    pub async fn run(self, host: &Arc<dyn LiveHost>, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() {
            if let Some(hold) = self.ask().await {
                self.serve(hold, host.as_ref(), &mut shutdown).await;
                // `serve` took the notice of the shutdown, and `changed` below would not say it again.
                if *shutdown.borrow() {
                    break;
                }
            }
            tokio::select! {
                () = sleep(self.ask_every()) => {},
                _ = shutdown.changed() => break,
            }
        }
        let release = self
            .leases
            .release(SCOPE, &self.workflow_id, &self.owner_id);
        if let Err(err) = release.await {
            self.log("lease", &err);
        }
    }

    /// Runs at each notice while this replica holds the workflow.
    async fn serve(
        &self,
        mut hold: Hold,
        host: &dyn LiveHost,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let every = Duration::from_millis(self.trigger.every_ms());
        // Before the first run, so what is said from then on is never missed.
        let mut ear = host.listen(&self.trigger.on);
        let mut due = true;
        let mut started = Instant::now();
        loop {
            // Taken before the lease is looked at: a freeze in between could cost it.
            let work = freeze().background().await;
            if self.is_old(&hold) {
                let thawed = hold.thaws != freeze().thaws();
                let Some(renewed) = self.ask().await else {
                    return;
                };
                hold = renewed;
                due |= thawed;
            }
            if due {
                started = Instant::now();
                // What a paused one would find, the first run after the pause finds.
                if !self.engine.is_paused(&self.workflow_id).await {
                    self.run_once(&mut hold).await;
                }
            }
            drop(work);
            if due {
                tokio::select! {
                    () = sleep_until(started + GAP) => {},
                    _ = shutdown.changed() => return,
                }
            }
            let next = (started + every, hold.renewed + self.renew_every());
            match wait(ear.as_mut(), next, hold.thaws, shutdown).await {
                Woke::Stop => return,
                woke => due = woke == Woke::Run,
            }
        }
    }

    /// One run, with the lease renewed meanwhile. A lease lost under it (this process was paused)
    /// does not stop it: a run that began ends.
    async fn run_once(&self, hold: &mut Hold) {
        let input = json!({ "body": self.trigger.body() });
        let options = CallOptions {
            started_by: Some("channel"),
            // Whoever holds the lease next runs it at once.
            made_up: Some(MadeUp::default()),
            ..CallOptions::default()
        };
        let run = self
            .engine
            .call_with_options(&self.workflow_id, input, options);
        let out = tokio::select! {
            out = run => out,
            never = self.keep(hold) => match never {},
        };
        if let Err(err) = out
            && err.code != CODE_WORKFLOW_SUSPENDED
            && err.code != CODE_RUN_RETRYING
            && !err.cancels_run()
        {
            self.log("run", &err);
        }
    }

    /// Renews the lease every third of it. One that is lost or not renewed leaves `hold` old, so
    /// it is asked for again before the next run.
    async fn keep(&self, hold: &mut Hold) -> std::convert::Infallible {
        loop {
            sleep(self.renew_every()).await;
            let asked = Instant::now();
            if matches!(self.acquire().await, Ok(true)) {
                *hold = Self::held_from(asked);
            }
        }
    }

    /// The lease, taken or renewed; `None` when another replica has it or the store did not answer.
    async fn ask(&self) -> Option<Hold> {
        let _work = freeze().background().await;
        let asked = Instant::now();
        match freeze().unless_lost(self.acquire()).await? {
            Ok(true) => Some(Self::held_from(asked)),
            Ok(false) => None,
            Err(err) => {
                self.log("lease", &err);
                None
            }
        }
    }

    async fn acquire(&self) -> Result<bool, BlokError> {
        let now = self.clock.now_ms();
        self.leases
            .acquire(
                SCOPE,
                &self.workflow_id,
                1,
                &self.owner_id,
                self.lease_ms,
                now,
            )
            .await
    }

    fn held_from(renewed: Instant) -> Hold {
        Hold {
            renewed,
            thaws: freeze().thaws(),
        }
    }

    /// Whether the lease has to be renewed before the next run.
    fn is_old(&self, hold: &Hold) -> bool {
        hold.renewed.elapsed() >= self.renew_every() || hold.thaws != freeze().thaws()
    }

    fn renew_every(&self) -> Duration {
        Duration::from_millis(self.lease_ms / 3)
    }

    fn ask_every(&self) -> Duration {
        Duration::from_millis(self.trigger.every_ms())
            .min(ASK_EVERY)
            .min(Duration::from_millis(self.lease_ms))
    }

    fn log(&self, what: &str, err: &BlokError) {
        eprintln!(
            "[blok-worker] channel trigger of {}: {what} failed with \"{}\": {}",
            self.workflow_id,
            err.code,
            err.told()
        );
    }
}

/// Waits for a channel, for the times of the next run and of the next renewal, for a thaw (what
/// was said while this process was frozen is gone), or for the end.
async fn wait(
    ear: &mut dyn Listener,
    (run_at, renew_at): (Instant, Instant),
    thaws: u64,
    shutdown: &mut watch::Receiver<bool>,
) -> Woke {
    let mut phase = freeze().watch();
    tokio::select! {
        biased;
        _ = shutdown.changed() => Woke::Stop,
        _ = phase.wait_for(|phase| phase.thaws != thaws) => Woke::Renew,
        heard = ear.next() => match heard {
            Heard::Changed => Woke::Run,
            Heard::Closing => Woke::Stop,
        },
        () = sleep_until(run_at) => Woke::Run,
        () = sleep_until(renew_at) => Woke::Renew,
    }
}
