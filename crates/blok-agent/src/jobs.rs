//! One-off commands (`blokctl cloud run`): each job of the config runs once in a container of the
//! app's image, and its state, exit code and last lines go out in every inventory until the control
//! plane drops it from the config.
//!
//! Once: the runtime keeps the container of a job that ended, so an agent that restarts finds it and
//! reports it instead of starting it again. Only a job that left the config is removed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use blok_cloud_core::types::{BuildState, JobSpec, JobStatus, OutputLine};
use tokio::sync::Mutex;

use crate::control::Control;
use crate::runtime::{JobRun, Runtime, render_env_file};
use crate::{Result, check_id, note};

/// The lines a job's status carries.
const TAIL: u32 = 300;
/// The bytes of text they carry at most, the newest kept: every heartbeat sends them again.
const TAIL_BYTES: usize = 128 * 1024;

/// Why a job was killed by [`Runtime::cap_job_disk`].
const OVER_DISK: &str = "stopped: it wrote more than 1 GiB, or 200,000 files, to its disk";

/// Runs the jobs of the config and keeps their status for the inventory.
pub struct Jobs {
    runtime: Arc<dyn Runtime>,
    control: Arc<dyn Control>,
    env_dir: PathBuf,
    every: Duration,
    statuses: StdMutex<BTreeMap<String, JobStatus>>,
    /// One removal pass at a time.
    cleaning: Mutex<()>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").finish_non_exhaustive()
    }
}

impl Jobs {
    /// `env_dir` holds a job's env file (`0600`, tmpfs on a host) while it starts.
    pub fn new(
        runtime: Arc<dyn Runtime>,
        control: Arc<dyn Control>,
        env_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            runtime,
            control,
            env_dir: env_dir.into(),
            every: Duration::from_secs(1),
            statuses: StdMutex::new(BTreeMap::new()),
            cleaning: Mutex::new(()),
        }
    }

    /// Starts the jobs not seen yet; removes the ones the config no longer lists.
    pub fn sync(self: &Arc<Self>, specs: &[JobSpec]) {
        let mut statuses = self.lock();
        statuses.retain(|id, _| specs.iter().any(|s| &s.id == id));
        for spec in specs {
            if statuses.contains_key(&spec.id) {
                continue;
            }
            statuses.insert(spec.id.clone(), queued(&spec.id));
            let (this, spec) = (Arc::clone(self), spec.clone());
            tokio::spawn(async move { this.follow(spec).await });
        }
        drop(statuses);
        let this = Arc::clone(self);
        tokio::spawn(async move { this.remove_absent().await });
    }

    /// The inventory's jobs.
    pub fn statuses(&self) -> Vec<JobStatus> {
        self.lock().values().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, JobStatus>> {
        self.statuses.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the job is still in the config.
    fn set(&self, id: &str, f: impl FnOnce(&mut JobStatus)) -> bool {
        let mut statuses = self.lock();
        let Some(status) = statuses.get_mut(id) else {
            return false;
        };
        f(status);
        true
    }

    async fn remove_absent(&self) {
        let _one = self.cleaning.lock().await;
        let held = match self.runtime.list_jobs().await {
            Ok(held) => held,
            Err(e) => return note(&format!("jobs: {e}")),
        };
        for id in held {
            let wanted = self.lock().contains_key(&id);
            if wanted {
                continue;
            }
            if let Err(e) = self.runtime.remove_job(&id).await {
                note(&format!("remove job {id}: {e}"));
            }
        }
    }

    async fn follow(self: Arc<Self>, spec: JobSpec) {
        if let Err(e) = self.run(&spec).await {
            note(&format!("job {}: {e}", spec.id));
            self.set(&spec.id, |s| {
                s.state = BuildState::Failed;
                s.error = Some(e.to_string());
            });
        }
        // Dropped from the config while it started: the pass that dropped it saw no container.
        if !self.set(&spec.id, |_| {}) {
            self.remove_absent().await;
        }
    }

    async fn run(&self, spec: &JobSpec) -> Result<()> {
        check_id("job", &spec.id)?;
        if self.runtime.job(&spec.id).await?.is_none() {
            self.start(spec).await?;
        }
        let mut over_disk = false;
        loop {
            // The state first: the lines read after an end are all of them.
            let run = self.runtime.job(&spec.id).await?.unwrap_or(JobRun::Lost);
            let lines = newest(self.runtime.logs(&spec.id, TAIL).await.unwrap_or_default());
            let wanted = self.set(&spec.id, |s| {
                report(s, run, lines);
                if over_disk && run != JobRun::Running {
                    s.error = Some(OVER_DISK.into());
                }
            });
            if run != JobRun::Running || !wanted {
                return Ok(());
            }
            match self.runtime.cap_job_disk(&spec.id, self.every).await {
                Ok(over) => over_disk |= over,
                // It may have ended since it was read; if not, the next pass looks again.
                Err(e) => {
                    note(&format!("job {}: {e}", spec.id));
                    tokio::time::sleep(self.every).await;
                }
            }
        }
    }

    async fn start(&self, spec: &JobSpec) -> Result<()> {
        let env = self.control.instance_env(&spec.id).await?;
        let file = self.env_dir.join(format!("{}.env", spec.id));
        crate::fsutil::private_dir(&self.env_dir)?;
        crate::fsutil::write_secret(&file, render_env_file(&env)?.as_bytes())?;
        let started = self.runtime.start_job(spec, &file).await;
        let _ = std::fs::remove_file(&file);
        started
    }
}

fn queued(id: &str) -> JobStatus {
    JobStatus {
        id: id.to_owned(),
        state: BuildState::Queued,
        exit_code: None,
        lines: Vec::new(),
        error: None,
    }
}

fn report(status: &mut JobStatus, run: JobRun, lines: Vec<OutputLine>) {
    status.lines = lines;
    match run {
        JobRun::Running => status.state = BuildState::Running,
        JobRun::Exited(code) => {
            status.state = if code == 0 {
                BuildState::Succeeded
            } else {
                BuildState::Failed
            };
            status.exit_code = Some(code);
        }
        JobRun::Lost => {
            status.state = BuildState::Failed;
            status.error = Some("the host went down while it ran".into());
        }
    }
}

/// The newest lines that fit [`TAIL_BYTES`].
pub(crate) fn newest(mut lines: Vec<OutputLine>) -> Vec<OutputLine> {
    let mut left = TAIL_BYTES;
    let kept = lines
        .iter()
        .rev()
        .take_while(|l| {
            let fits = l.text.len() <= left;
            left = left.saturating_sub(l.text.len());
            fits
        })
        .count();
    lines.drain(..lines.len() - kept);
    lines
}
