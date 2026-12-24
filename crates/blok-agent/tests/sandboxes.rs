//! The life of a sandbox, against a host and a control plane that are made up: every end, what a
//! restarted agent finds, and that a process never starts twice.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_agent::control::LogLine;
use blok_agent::sandbox::{Hold, Metadata, Process, SandboxHost, Sandboxes, StartError, Store};
use blok_agent::{AgentError, Result};
use blok_cloud_core::sandbox::{
    SandboxReason, SandboxSecrets, SandboxSpec, SandboxState, SandboxTarget, sandbox_address,
};

#[path = "common/sandboxes.rs"]
mod control;
use control::{FakeControl, spec};

type Test = std::result::Result<(), Box<dyn Error>>;

#[derive(Default)]
struct World {
    processes: HashMap<String, Process>,
    frozen: HashSet<String>,
    started: HashSet<String>,
    calls: Vec<String>,
}

/// A host whose sandboxes are entries in a map. It outlives the agents of a test.
#[derive(Default)]
struct FakeHost {
    world: Mutex<World>,
    slow_pull: AtomicBool,
    no_image: AtomicBool,
    no_freeze: AtomicBool,
    no_thaw: AtomicBool,
}

impl FakeHost {
    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, id: &str, process: Process) {
        self.world().processes.insert(id.into(), process);
    }

    fn calls(&self, name: &str) -> usize {
        self.world().calls.iter().filter(|c| *c == name).count()
    }
}

#[async_trait]
impl SandboxHost for FakeHost {
    async fn pull(
        &self,
        _: &SandboxSpec,
        _: &SandboxSecrets,
    ) -> std::result::Result<Hold, StartError> {
        if self.slow_pull.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.no_image.load(Ordering::SeqCst) {
            return Err(StartError {
                reason: SandboxReason::ImageNotFound,
                message: "manifest unknown".into(),
            });
        }
        Ok(Hold::default())
    }

    async fn start(&self, spec: &SandboxSpec, _: u16, _: &SandboxSecrets) -> Result<()> {
        let mut world = self.world();
        world.calls.push("start".into());
        world.started.insert(spec.id.clone());
        world.processes.insert(spec.id.clone(), Process::Running(1));
        Ok(())
    }

    fn started(&self, id: &str) -> bool {
        self.world().started.contains(id)
    }

    async fn process(&self, id: &str) -> Process {
        let world = self.world();
        world.processes.get(id).copied().unwrap_or(Process::Lost)
    }

    async fn ended(&self, _: u32) {
        // One pid for all: the caller asks which it was.
        while self
            .world()
            .processes
            .values()
            .any(|p| matches!(p, Process::Running(_)))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn freeze(&self, id: &str) -> Result<()> {
        if self.no_freeze.load(Ordering::SeqCst) {
            return Err(AgentError::Runtime("no room".into()));
        }
        let mut world = self.world();
        world.processes.insert(id.into(), Process::Ended(137));
        world.frozen.insert(id.into());
        Ok(())
    }

    fn frozen(&self, id: &str) -> bool {
        self.world().frozen.contains(id)
    }

    async fn thaw(&self, id: &str) -> Result<()> {
        self.world().frozen.remove(id);
        if self.no_thaw.load(Ordering::SeqCst) {
            return Err(AgentError::Runtime("damaged".into()));
        }
        self.set(id, Process::Running(1));
        Ok(())
    }

    async fn kill(&self, id: &str, _: u32) -> Result<()> {
        self.set(id, Process::Ended(143));
        Ok(())
    }

    async fn remove(&self, id: &str, _: u32) -> Result<()> {
        let mut world = self.world();
        world.processes.remove(id);
        world.calls.push("remove".into());
        Ok(())
    }

    async fn list(&self) -> Result<Vec<String>> {
        Ok(self.world().processes.keys().cloned().collect())
    }

    fn logs(&self, _: &str, _: u32) -> Vec<LogLine> {
        Vec::new()
    }
}

struct Bed {
    host: Arc<FakeHost>,
    control: Arc<FakeControl>,
    metadata: Metadata,
    folder: tempfile::TempDir,
}

impl Bed {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            host: Arc::default(),
            control: Arc::default(),
            metadata: Metadata::default(),
            folder: tempfile::tempdir()?,
        })
    }

    /// Runs `during` with an agent of its own runtime, which dies with everything it was doing.
    fn agent<T>(&self, during: impl Future<Output = Result<T>>) -> Result<T> {
        let runtime = tokio::runtime::Runtime::new()?;
        let out = runtime.block_on(async {
            let agent = Sandboxes::new(
                self.host.clone(),
                Store::new(self.folder.path())?,
                self.control.clone(),
                self.metadata.clone(),
            );
            agent.resume()?;
            tokio::spawn(agent.run());
            during.await
        });
        runtime.shutdown_background();
        out
    }
}

const RUNNING: SandboxTarget = SandboxTarget::Running;
const FROZEN: SandboxTarget = SandboxTarget::Frozen;
const REMOVED: SandboxTarget = SandboxTarget::Removed;

#[test]
fn it_runs_ends_and_goes() -> Test {
    let bed = Bed::new()?;
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.host.set("a", Process::Ended(7));
        let end = bed.control.reported("a", SandboxState::Exited).await?;
        assert_eq!((end.exit_code, end.started), (Some(7), true));
        bed.control.want(vec![spec("a", REMOVED, 2)]);
        let gone = bed.control.reported("a", SandboxState::Removed).await?;
        // The end is still told, for a control plane that missed it.
        assert_eq!((gone.exit_code, gone.epoch), (Some(7), 2));
        Ok(())
    })?;
    assert!(!bed.folder.path().join("a").exists());
    assert_eq!(bed.host.calls("start"), 1);
    Ok(())
}

#[test]
fn a_kill_nobody_asked_for_is_the_memory() -> Test {
    let bed = Bed::new()?;
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.host.set("a", Process::Ended(137));
        let end = bed.control.reported("a", SandboxState::Failed).await?;
        assert_eq!(end.reason, Some(SandboxReason::OutOfMemory));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn its_time_runs_out() -> Test {
    let bed = Bed::new()?;
    let mut one = spec("a", RUNNING, 1);
    one.timeout_secs = Some(1);
    bed.control.want(vec![one]);
    bed.agent(async {
        let end = bed.control.reported("a", SandboxState::Failed).await?;
        assert_eq!(end.reason, Some(SandboxReason::TimedOut));
        assert_eq!(end.exit_code, Some(143));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn frozen_time_does_not_count_and_the_wake_brings_metadata() -> Test {
    let bed = Bed::new()?;
    let limited = |target, epoch| {
        let mut one = spec("a", target, epoch);
        one.timeout_secs = Some(2);
        one
    };
    bed.control.want(vec![limited(RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.control.want(vec![limited(FROZEN, 2)]);
        bed.control.reported("a", SandboxState::Frozen).await?;
        tokio::time::sleep(Duration::from_millis(2_200)).await;
        bed.control.forget();
        let mut wake = limited(RUNNING, 3);
        wake.metadata.insert("RUN".into(), "r2".into());
        bed.control.want(vec![wake]);
        let back = bed.control.reported("a", SandboxState::Running).await?;
        assert_eq!((back.epoch, back.error), (3, None));
        let address = sandbox_address(0).parse();
        let seen = address.ok().and_then(|a| bed.metadata.get(a));
        assert_eq!(seen.and_then(|m| m.get("RUN").cloned()), Some("r2".into()));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(matches!(bed.host.process("a").await, Process::Running(_)));
        bed.control.reported("a", SandboxState::Failed).await?;
        Ok(())
    })?;
    assert_eq!(bed.host.calls("start"), 1);
    Ok(())
}

#[test]
fn a_freeze_that_fails_leaves_it_running() -> Test {
    let bed = Bed::new()?;
    bed.host.no_freeze.store(true, Ordering::SeqCst);
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.control.forget();
        bed.control.want(vec![spec("a", FROZEN, 2)]);
        let still = bed.control.reported("a", SandboxState::Running).await?;
        assert_eq!(still.epoch, 2);
        assert!(still.error.is_some_and(|e| e.contains("no room")));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn a_restore_that_fails_never_starts_it_again() -> Test {
    let bed = Bed::new()?;
    bed.host.no_thaw.store(true, Ordering::SeqCst);
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.control.want(vec![spec("a", FROZEN, 2)]);
        bed.control.reported("a", SandboxState::Frozen).await?;
        bed.control.want(vec![spec("a", RUNNING, 3)]);
        let end = bed.control.reported("a", SandboxState::Failed).await?;
        assert_eq!(end.reason, Some(SandboxReason::RestoreFailed));
        Ok(())
    })?;
    assert_eq!(bed.host.calls("start"), 1);
    Ok(())
}

#[test]
fn a_missing_image_and_a_removal_during_the_pull() -> Test {
    let bed = Bed::new()?;
    bed.host.no_image.store(true, Ordering::SeqCst);
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        let end = bed.control.reported("a", SandboxState::Failed).await?;
        assert_eq!(end.reason, Some(SandboxReason::ImageNotFound));
        assert!(!end.started);
        bed.host.slow_pull.store(true, Ordering::SeqCst);
        bed.control.want(vec![spec("b", RUNNING, 1)]);
        bed.control.reported("b", SandboxState::Starting).await?;
        bed.control.want(vec![spec("b", REMOVED, 2)]);
        let gone = bed.control.reported("b", SandboxState::Removed).await?;
        assert!(!gone.started);
        Ok(())
    })?;
    assert_eq!(bed.host.calls("start"), 0);
    Ok(())
}

#[test]
fn a_restarted_agent_goes_on_without_the_control_plane() -> Test {
    let bed = Bed::new()?;
    let ids = ["runs", "sleeps", "ended", "lost"];
    let all = |target| ids.map(|id| spec(id, target, 1)).to_vec();
    bed.control.want(all(RUNNING));
    bed.agent(async {
        for id in ids {
            bed.control.reported(id, SandboxState::Running).await?;
        }
        let mut wanted = all(RUNNING);
        wanted[1] = spec("sleeps", FROZEN, 2);
        bed.control.want(wanted);
        bed.control.reported("sleeps", SandboxState::Frozen).await?;
        Ok(())
    })?;
    bed.control.forget();
    bed.control.down.store(true, Ordering::SeqCst);
    bed.host.set("ended", Process::Ended(0));
    bed.host.set("lost", Process::Lost);
    bed.host.set("stranger", Process::Running(1));
    bed.agent(async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Nobody confirmed that this one may go.
        assert!(matches!(
            bed.host.process("stranger").await,
            Process::Running(_)
        ));
        bed.control.down.store(false, Ordering::SeqCst);
        bed.control.reported("runs", SandboxState::Running).await?;
        bed.control.reported("sleeps", SandboxState::Frozen).await?;
        bed.control.reported("ended", SandboxState::Exited).await?;
        let lost = bed.control.reported("lost", SandboxState::Failed).await?;
        assert_eq!(lost.reason, Some(SandboxReason::HostLost));
        for _ in 0..400 {
            if bed.host.process("stranger").await == Process::Lost {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(AgentError::Invalid("the stranger stayed".into()))
    })?;
    assert_eq!(bed.host.calls("start"), ids.len());
    Ok(())
}

#[test]
fn a_lost_data_folder_never_starts_it_again() -> Test {
    let bed = Bed::new()?;
    bed.host.set("a", Process::Running(1));
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        let lost = bed.control.reported("a", SandboxState::Failed).await?;
        assert_eq!(lost.reason, Some(SandboxReason::HostLost));
        assert!(lost.started);
        Ok(())
    })?;
    assert_eq!(bed.host.calls("start"), 0);
    Ok(())
}

#[test]
fn one_the_control_plane_forgot_is_removed() -> Test {
    let bed = Bed::new()?;
    bed.control.want(vec![spec("a", RUNNING, 1)]);
    bed.agent(async {
        bed.control.reported("a", SandboxState::Running).await?;
        bed.control.want(Vec::new());
        bed.control.reported("a", SandboxState::Removed).await?;
        Ok(())
    })?;
    assert!(bed.host.world().processes.is_empty());
    Ok(())
}
