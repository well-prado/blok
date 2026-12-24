//! One sandbox, from its first wish until nothing is left of it. The worker compares what is with
//! what is wanted, does one thing about it and looks again, so it does not matter which wishes came
//! while it was busy.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blok_cloud_core::sandbox::{
    SandboxReason, SandboxReport, SandboxSecrets, SandboxSpec, SandboxState, SandboxTarget,
};
use tokio::sync::watch;

use super::host::{Hold, Process, StartError};
use super::store::{Phase, Record};
use super::{RETRY, RETRY_MAX, Sandboxes};
use crate::jobs::newest;
use crate::runtime::now_rfc3339;
use crate::{AgentError, note};

/// The lines an end is reported with.
const TAIL: u32 = 100;
/// `SIGKILL`. The agent did not send it, so the kernel did, for the memory.
const KILLED: i32 = 137;

type Wishes = watch::Receiver<SandboxSpec>;

/// How a sandbox came to its end.
struct End {
    state: SandboxState,
    exit_code: Option<i32>,
    reason: Option<SandboxReason>,
    error: Option<String>,
}

impl End {
    fn failed(reason: SandboxReason, error: impl Into<String>) -> Self {
        Self {
            state: SandboxState::Failed,
            exit_code: None,
            reason: Some(reason),
            error: Some(error.into()),
        }
    }

    /// The process ended without being asked to.
    fn of(process: Process) -> Self {
        match process {
            Process::Ended(KILLED) => Self {
                exit_code: Some(KILLED),
                ..Self::failed(SandboxReason::OutOfMemory, "it went over its memory")
            },
            Process::Ended(code) => Self {
                state: SandboxState::Exited,
                exit_code: Some(code),
                reason: None,
                error: None,
            },
            _ => Self::failed(SandboxReason::HostLost, "the host went down under it"),
        }
    }
}

impl Record {
    pub(super) const fn new(spec: SandboxSpec, slot: u16) -> Self {
        Self {
            spec,
            phase: Phase::New,
            epoch: 0,
            slot,
            ran_ms: 0,
            since_ms: 0,
            end: None,
        }
    }

    /// Running time so far.
    fn ran(&self) -> u64 {
        self.ran_ms + now_ms().saturating_sub(self.since_ms)
    }
}

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Works on `record` until its sandbox is removed.
pub(super) async fn work(all: Arc<Sandboxes>, record: Record, mut wishes: Wishes) {
    let mut one = One { all, record };
    one.look().await;
    loop {
        let wish = wishes.borrow_and_update().clone();
        one.take(wish);
        match (one.record.phase, one.record.spec.target) {
            (_, SandboxTarget::Removed) => return one.remove().await,
            (Phase::New, _) => one.start(&mut wishes).await,
            (Phase::Running, SandboxTarget::Frozen) if one.record.epoch < one.record.spec.epoch => {
                one.freeze().await;
            }
            (Phase::Running, _) => one.watch(&mut wishes).await,
            (Phase::Frozen, SandboxTarget::Running) => one.thaw().await,
            (Phase::Frozen, _) => wait(&mut wishes).await,
            (Phase::Ended, _) => {
                one.clear().await;
                wait(&mut wishes).await;
            }
        }
    }
}

/// Until there is a new wish. The sender lives as long as the worker is employed.
async fn wait(wishes: &mut Wishes) {
    if wishes.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn removal(wishes: &mut Wishes) {
    let removed = |s: &SandboxSpec| s.target == SandboxTarget::Removed;
    if wishes.wait_for(removed).await.is_err() {
        std::future::pending::<()>().await;
    }
}

struct One {
    all: Arc<Sandboxes>,
    record: Record,
}

impl One {
    fn id(&self) -> &str {
        &self.record.spec.id
    }

    fn save(&self) {
        if let Err(e) = self.all.store.save(&self.record) {
            note(&format!("sandbox {}: {e}", self.id()));
        }
    }

    /// Saves the wish before anything is done about it. What it may read comes first too, so a
    /// process that wakes finds what its wake came with.
    fn take(&mut self, wish: SandboxSpec) {
        let metadata = wish.metadata.clone();
        self.all.metadata.set(self.record.slot, metadata);
        if wish != self.record.spec || self.record.phase == Phase::New {
            self.record.spec = wish;
            self.save();
        }
    }

    /// Compares the record of an agent that stopped with what is there.
    async fn look(&mut self) {
        let host = Arc::clone(&self.all.host);
        if self.record.phase == Phase::Ended {
            if let Some(end) = self.record.end.clone() {
                self.all.report(end);
            }
            return;
        }
        if host.frozen(self.id()) {
            if self.record.phase == Phase::Running {
                // The time between its freeze and now counts as run: nobody saw when it froze.
                self.record.ran_ms = self.record.ran();
            }
            return self.become_(Phase::Frozen, None);
        }
        match (host.process(self.id()).await, host.started(self.id())) {
            (Process::Running(_), true) => {
                if self.record.phase != Phase::Running {
                    self.record.since_ms = now_ms();
                }
                self.become_(Phase::Running, None);
            }
            // Nothing of it ever ran.
            (Process::Lost, false) => self.record.phase = Phase::New,
            // Its container is here but its folder is not: it ran, and cannot be gone on with.
            (_, false) => self.end(End::of(Process::Lost)),
            (process, true) => self.end(End::of(process)),
        }
    }

    /// Notes and reports a state that is not an end, as the answer to the current wish.
    fn become_(&mut self, phase: Phase, error: Option<String>) {
        self.record.phase = phase;
        self.record.epoch = self.record.spec.epoch;
        self.save();
        let state = match phase {
            Phase::Frozen => SandboxState::Frozen,
            Phase::Running => SandboxState::Running,
            Phase::New | Phase::Ended => SandboxState::Starting,
        };
        self.all.report(SandboxReport {
            id: self.id().to_owned(),
            epoch: self.record.epoch,
            state,
            started: phase != Phase::New,
            exit_code: None,
            reason: None,
            error,
            lines: Vec::new(),
            at: now_rfc3339(),
        });
    }

    fn end(&mut self, end: End) {
        let report = self.note_end(end);
        self.all.report(report);
    }

    fn note_end(&mut self, end: End) -> SandboxReport {
        self.record.phase = Phase::Ended;
        self.record.epoch = self.record.spec.epoch;
        let report = SandboxReport {
            id: self.id().to_owned(),
            epoch: self.record.epoch,
            state: end.state,
            started: end.reason == Some(SandboxReason::HostLost)
                || self.all.host.started(self.id()),
            exit_code: end.exit_code,
            reason: end.reason,
            error: end.error,
            lines: newest(self.all.host.logs(self.id(), TAIL)),
            at: now_rfc3339(),
        };
        self.record.end = Some(report.clone());
        self.save();
        report
    }

    async fn start(&mut self, wishes: &mut Wishes) {
        self.become_(Phase::New, None);
        let got = tokio::select! {
            got = self.prepare() => got,
            () = removal(wishes) => return,
        };
        let host = Arc::clone(&self.all.host);
        let failed = match got {
            Ok((secrets, _hold)) => {
                let (spec, slot) = (&self.record.spec, self.record.slot);
                let started = host.start(spec, slot, &secrets).await;
                started.map_err(|e| StartError {
                    reason: SandboxReason::StartFailed,
                    message: e.to_string(),
                })
            }
            Err(e) => Err(e),
        };
        match failed {
            Ok(()) => {
                self.record.since_ms = now_ms();
                self.become_(Phase::Running, None);
            }
            Err(e) => self.end(End::failed(e.reason, e.message)),
        }
    }

    /// The secrets and the image. A control plane that does not answer is asked again; one that
    /// refuses ends the sandbox.
    async fn prepare(&self) -> Result<(SandboxSecrets, Hold), StartError> {
        let mut wait = RETRY;
        let mut said = String::new();
        let secrets = loop {
            match self.all.control.sandbox_secrets(self.id()).await {
                Ok(secrets) => break secrets,
                Err(AgentError::Unreachable(e)) => {
                    // The first image of a repository waits for its login for many seconds: once is enough.
                    if said != e {
                        note(&format!("sandbox {}: {e}", self.id()));
                        said = e;
                    }
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(RETRY_MAX);
                }
                Err(e) => {
                    return Err(StartError {
                        reason: SandboxReason::StartFailed,
                        message: e.to_string(),
                    });
                }
            }
        };
        let hold = self.all.host.pull(&self.record.spec, &secrets).await?;
        Ok((secrets, hold))
    }

    /// Until its process ends, its time is up or there is a new wish.
    async fn watch(&mut self, wishes: &mut Wishes) {
        let host = Arc::clone(&self.all.host);
        let pid = match host.process(self.id()).await {
            Process::Running(pid) => pid,
            process => return self.end(End::of(process)),
        };
        if self.record.epoch < self.record.spec.epoch {
            self.become_(Phase::Running, None);
        }
        let left = self.record.spec.timeout_secs.map(|limit| {
            Duration::from_millis((limit.saturating_mul(1_000)).saturating_sub(self.record.ran()))
        });
        let time_up = async {
            match left {
                Some(left) => tokio::time::sleep(left).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = host.ended(pid) => {}
            () = wait(wishes) => {}
            () = time_up => self.time_out().await,
        }
    }

    async fn time_out(&mut self) {
        let exit_code = self.kill().await;
        let limit = self.record.spec.timeout_secs.unwrap_or(0);
        self.end(End {
            exit_code,
            ..End::failed(
                SandboxReason::TimedOut,
                format!("it ran for its {limit} seconds"),
            )
        });
    }

    async fn kill(&self) -> Option<i32> {
        let grace = self.record.spec.grace_secs;
        if let Err(e) = self.all.host.kill(self.id(), grace).await {
            note(&format!("sandbox {}: {e}", self.id()));
        }
        match self.all.host.process(self.id()).await {
            Process::Ended(code) => Some(code),
            _ => None,
        }
    }

    async fn freeze(&mut self) {
        let ran = self.record.ran();
        let host = Arc::clone(&self.all.host);
        let result = host.freeze(self.id()).await;
        if host.frozen(self.id()) {
            self.record.ran_ms = ran;
            return self.become_(Phase::Frozen, None);
        }
        // Not frozen: it runs on, or it ended first, which the next look tells.
        let error = result.err().map(|e| format!("not frozen: {e}"));
        match host.process(self.id()).await {
            Process::Running(_) => self.become_(Phase::Running, error),
            process => self.end(End::of(process)),
        }
    }

    async fn thaw(&mut self) {
        match self.all.host.thaw(self.id()).await {
            Ok(()) => {
                self.record.since_ms = now_ms();
                self.become_(Phase::Running, None);
            }
            Err(e) => self.end(End::failed(SandboxReason::RestoreFailed, e.to_string())),
        }
    }

    /// Frees all but the folder, which keeps the output until the sandbox is removed.
    async fn clear(&self) {
        let mut wait = RETRY;
        while let Err(e) = self.all.host.remove(self.id(), 0).await {
            note(&format!("sandbox {}: {e}", self.id()));
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MAX);
        }
    }

    async fn remove(mut self) {
        if self.record.phase == Phase::Running {
            let exit_code = self.kill().await;
            // Told only once nothing is left.
            self.note_end(End {
                state: SandboxState::Removed,
                exit_code,
                reason: None,
                error: None,
            });
        }
        self.clear().await;
        let mut last = self.record.end.take().unwrap_or_else(|| SandboxReport {
            id: self.id().to_owned(),
            epoch: 0,
            state: SandboxState::Removed,
            started: self.all.host.started(self.id()),
            exit_code: None,
            reason: None,
            error: None,
            lines: Vec::new(),
            at: now_rfc3339(),
        });
        last.epoch = self.record.spec.epoch;
        last.state = SandboxState::Removed;
        if let Err(e) = self.all.store.remove(self.id()) {
            note(&format!("sandbox {}: {e}", self.id()));
        }
        self.all.metadata.clear(self.record.slot);
        self.all.report(last);
        self.all.dismiss(&self.record.spec.id);
    }
}
