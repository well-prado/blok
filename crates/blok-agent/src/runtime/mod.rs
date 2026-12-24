//! Where instances run. [`PodmanRuntime`] drives Podman Quadlet units through systemd;
//! [`ProcessRuntime`] runs a local command per instance (tests, hosts without Podman).

mod gvisor;
mod podman;
mod process;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::types::{InstanceSpec, JobSpec};
use tokio::io::AsyncRead;

pub(crate) use gvisor::{RUNSC, parse_log};
pub use podman::PodmanRuntime;
pub(crate) use podman::{ensure_id_ranges, run as podman_run};
pub use process::ProcessRuntime;

use crate::Result;
use crate::control::LogLine;

/// CPU and memory of one running instance.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub cpu_pct: f64,
    pub mem_mb: u64,
}

/// An image stream (`podman save` output).
pub type ImageStream = Box<dyn AsyncRead + Send + Unpin>;

/// Where a job this runtime was given is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRun {
    Running,
    Exited(i32),
    /// It started and never ended: the host went down under it.
    Lost,
}

fn no_jobs<T>() -> Result<T> {
    Err(crate::AgentError::Runtime(
        "this runtime runs no one-off commands".into(),
    ))
}

/// What is kept of an instance while it sleeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Frozen {
    /// When its next run, job or cron is due (`None`: only a request wakes it).
    pub next_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn no_sleep<T>() -> Result<T> {
    Err(crate::AgentError::Runtime(
        "this runtime freezes no instance".into(),
    ))
}

/// What the reconciler asks of the place instances run.
#[async_trait]
pub trait Runtime: Send + Sync {
    /// Starts (or restarts) the instance with its env file, listening on `bind:port`; one with
    /// `sleep` listens on [`Self::sleeper_address`] instead, and never starts from a frozen image.
    async fn start(&self, spec: &InstanceSpec, bind: &str, env_file: Option<&Path>) -> Result<()>;
    /// Sends `SIGTERM` (a graceful stop), waits for the exit and removes the instance.
    async fn stop(&self, instance: &str) -> Result<()>;
    /// The instances this runtime holds (running or not), to stop the ones no config names.
    async fn list(&self) -> Result<Vec<String>>;
    /// Whether the instance is running now.
    async fn is_running(&self, instance: &str) -> Result<bool>;
    /// CPU and memory per running instance (best effort: missing ones are left out).
    async fn stats(&self) -> HashMap<String, Stats>;
    /// The last `tail` lines of the instance's output.
    async fn logs(&self, instance: &str, tail: u32) -> Result<Vec<LogLine>>;
    /// Builds the image of the context folder `dir` (with its `Dockerfile`) as `image`; the image's
    /// ID (`sha256:<hash of its config>`), the one digest that stays the same on another host.
    async fn build(&self, dir: &Path, image: &str) -> Result<String>;
    /// The image of `digest` as a `podman save` archive, for a peer.
    async fn save_image(&self, digest: &str) -> Result<ImageStream>;

    /// Deletes the images of apps that `keep` (digests and names) does not name and no container uses.
    async fn remove_images(&self, _keep: &BTreeSet<String>) -> Result<()> {
        Ok(())
    }

    /// Whether instances can sleep here; the ones with `sleep` run as the others when not.
    async fn can_freeze(&self) -> bool {
        false
    }
    /// Where an instance that may sleep listens (`host:port`): a gate has its public address.
    fn sleeper_address(&self, spec: &InstanceSpec) -> String {
        format!("127.0.0.1:{}", spec.port)
    }
    /// Whether the instance, running or frozen, was started as one that may sleep.
    async fn may_sleep(&self, _instance: &str) -> bool {
        false
    }
    /// Freezes the running instance, which ends it until [`Self::restore`].
    async fn freeze(&self, _instance: &str, _frozen: &Frozen) -> Result<()> {
        no_sleep()
    }
    /// Starts the frozen instance where it was. After an error it may be gone: start it again.
    async fn restore(&self, _instance: &str) -> Result<()> {
        no_sleep()
    }
    /// Starts an instance that may sleep from nothing, whatever is left of it.
    async fn restart(&self, _instance: &str) -> Result<()> {
        no_sleep()
    }
    /// The instance, when it is frozen now.
    async fn frozen(&self, _instance: &str) -> Option<Frozen> {
        None
    }

    /// Starts a one-off command and answers once it runs; its output is read with [`Self::logs`].
    async fn start_job(&self, _job: &JobSpec, _env_file: &Path) -> Result<()> {
        no_jobs()
    }
    /// Where the job is; `None` when this runtime was never given it (or removed it).
    async fn job(&self, _id: &str) -> Result<Option<JobRun>> {
        no_jobs()
    }
    /// Watches the running job's disk for `time` and kills it once it wrote more than a job may;
    /// whether it did.
    async fn cap_job_disk(&self, _id: &str, time: Duration) -> Result<bool> {
        tokio::time::sleep(time).await;
        Ok(false)
    }
    /// The jobs this runtime holds, ended ones included.
    async fn list_jobs(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Stops the job if it still runs and forgets it, its output included.
    async fn remove_job(&self, _id: &str) -> Result<()> {
        no_jobs()
    }
}

/// `KEY=VALUE` lines of an env file (as `--env-file` reads them).
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.to_owned()))
        .collect()
}

/// An env file from a map. A value with a newline cannot be expressed: it is refused.
pub fn render_env_file<'a>(
    env: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Result<String> {
    let mut out = String::new();
    for (k, v) in env {
        let key_ok = !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !key_ok || v.contains(['\n', '\r']) {
            return Err(crate::AgentError::Invalid(format!(
                "env {k:?} cannot be written to an env file (name [A-Za-z0-9_], no newline in the value)"
            )));
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
        out.push('\n');
    }
    Ok(out)
}

/// The current time as RFC 3339 (`collectedAt`, log lines).
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
