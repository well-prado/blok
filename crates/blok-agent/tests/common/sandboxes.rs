//! A made-up control plane for sandboxes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_agent::control::SandboxControl;
use blok_agent::{AgentError, Result};
use blok_cloud_core::sandbox::{
    SandboxList, SandboxReport, SandboxSecrets, SandboxSpec, SandboxState, SandboxTarget,
};

/// A control plane that lists what it was told and keeps every report.
#[derive(Default)]
pub struct FakeControl {
    list: Mutex<SandboxList>,
    reports: Mutex<Vec<SandboxReport>>,
    pub down: AtomicBool,
}

impl FakeControl {
    pub fn want(&self, sandboxes: Vec<SandboxSpec>) {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        list.revision += 1;
        list.sandboxes = sandboxes;
    }

    fn answer<T>(&self, value: T) -> Result<T> {
        if self.down.load(Ordering::SeqCst) {
            return Err(AgentError::Unreachable("down".into()));
        }
        Ok(value)
    }

    /// The first report of `id` that `is`, waited for.
    pub async fn reported(&self, id: &str, is: SandboxState) -> Result<SandboxReport> {
        for _ in 0..2_000 {
            let found = {
                let all = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
                all.iter().find(|r| r.id == id && r.state == is).cloned()
            };
            if let Some(report) = found {
                return Ok(report);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(AgentError::Invalid(format!(
            "{id} was never {is:?}: {:?}",
            self.reports
        )))
    }

    pub fn forget(&self) {
        let mut all = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
        all.clear();
    }
}

#[async_trait]
impl SandboxControl for FakeControl {
    async fn sandboxes(&self, after: Option<u64>) -> Result<SandboxList> {
        for _ in 0..20 {
            let list = self
                .list
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if after != Some(list.revision) {
                return self.answer(list);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // No news: the revision alone says so, and the list is not to be read.
        self.answer(SandboxList {
            revision: after.unwrap_or(0),
            sandboxes: Vec::new(),
        })
    }

    async fn sandbox_secrets(&self, _: &str) -> Result<SandboxSecrets> {
        self.answer(SandboxSecrets::default())
    }

    async fn report_sandboxes(&self, reports: &[SandboxReport]) -> Result<()> {
        self.answer(())?;
        let mut all = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
        all.extend_from_slice(reports);
        Ok(())
    }
}

pub fn spec(id: &str, target: SandboxTarget, epoch: u64) -> SandboxSpec {
    SandboxSpec {
        id: id.into(),
        image: "r.example/x:1".into(),
        command: None,
        cpu: 1.0,
        mem_mb: 512,
        disk_mb: 512,
        timeout_secs: None,
        target,
        epoch,
        metadata: serde_json::Map::new(),
        grace_secs: 1,
    }
}
