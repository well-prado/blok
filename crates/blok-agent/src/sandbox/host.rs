//! What the agent asks of the place sandboxes run.

use async_trait::async_trait;
use blok_cloud_core::sandbox::{SandboxReason, SandboxSecrets, SandboxSpec};
use tokio::sync::OwnedRwLockReadGuard;

use crate::Result;
use crate::control::LogLine;

/// Where a sandbox's process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Process {
    Running(u32),
    Ended(i32),
    /// There is no container of it, or one that never saw its end: the host went down.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartError {
    pub reason: SandboxReason,
    pub message: String,
}

/// Keeps a pulled image from being cleaned up until its sandbox runs.
#[derive(Debug, Default)]
pub struct Hold(#[allow(dead_code)] pub(super) Option<OwnedRwLockReadGuard<()>>);

#[async_trait]
pub trait SandboxHost: Send + Sync {
    /// Gets the image. Dropping the future gives up.
    async fn pull(
        &self,
        spec: &SandboxSpec,
        secrets: &SandboxSecrets,
    ) -> std::result::Result<Hold, StartError>;
    /// Starts the sandbox from its pulled image. Never dropped half way: what it began, it ends.
    async fn start(&self, spec: &SandboxSpec, slot: u16, secrets: &SandboxSecrets) -> Result<()>;
    /// Whether its process was ever started: then it never is again.
    fn started(&self, id: &str) -> bool;
    async fn process(&self, id: &str) -> Process;
    /// Returns once the process `pid` is gone.
    async fn ended(&self, pid: u32);
    /// Writes the running sandbox to disk, which ends its process.
    async fn freeze(&self, id: &str) -> Result<()>;
    /// Whether a whole frozen image of it is here.
    fn frozen(&self, id: &str) -> bool;
    /// Goes on from the frozen image, which is used up.
    async fn thaw(&self, id: &str) -> Result<()>;
    /// `SIGTERM`, then `SIGKILL`; its end can be read after.
    async fn kill(&self, id: &str, grace_secs: u32) -> Result<()>;
    /// Ends it if it runs, and leaves nothing of it but its folder.
    async fn remove(&self, id: &str, grace_secs: u32) -> Result<()>;
    /// The ids of every sandbox's container here.
    async fn list(&self) -> Result<Vec<String>>;
    fn logs(&self, id: &str, tail: u32) -> Vec<LogLine>;
}
