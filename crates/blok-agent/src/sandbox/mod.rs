//! Sandboxes on this host (BLOK Cloud ADR 0057): the agent follows the control plane's list with a
//! long poll, gives each sandbox a [`worker`] of its own and reports what became of it until the
//! control plane has it. What runs goes on when the control plane or the agent goes away.

mod host;
mod metadata;
mod podman;
mod store;
mod worker;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use blok_cloud_core::sandbox::{
    SANDBOX_SLOTS, SandboxList, SandboxReport, SandboxSpec, SandboxTarget,
};
use tokio::sync::{Notify, watch};

use crate::control::{LogLine, SandboxControl};
use crate::{AgentError, Result, check_id, note};

pub use host::{Hold, Process, SandboxHost, StartError};
pub use metadata::Metadata;
pub use podman::{PodmanSandboxes, load_firewall, write_back_early};
pub use store::{Phase, Record, Store};

/// The first wait after a request that failed; it doubles up to [`RETRY_MAX`].
const RETRY: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(10);
/// Reports of one request.
const REPORTS: usize = 50;

struct Worker {
    wish: watch::Sender<SandboxSpec>,
    slot: u16,
}

/// Every sandbox of this host.
pub struct Sandboxes {
    host: Arc<dyn SandboxHost>,
    store: Store,
    control: Arc<dyn SandboxControl>,
    metadata: Metadata,
    workers: Mutex<HashMap<String, Worker>>,
    /// The newest state of each sandbox the control plane has not taken yet.
    outbox: Mutex<BTreeMap<String, SandboxReport>>,
    news: Notify,
}

impl std::fmt::Debug for Sandboxes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sandboxes").finish_non_exhaustive()
    }
}

impl Sandboxes {
    pub fn new(
        host: Arc<dyn SandboxHost>,
        store: Store,
        control: Arc<dyn SandboxControl>,
        metadata: Metadata,
    ) -> Arc<Self> {
        Arc::new(Self {
            host,
            store,
            control,
            metadata,
            workers: Mutex::default(),
            outbox: Mutex::default(),
            news: Notify::new(),
        })
    }

    /// Goes on with the sandboxes of before this agent started, without asking anyone.
    pub fn resume(self: &Arc<Self>) -> Result<()> {
        let mut workers = lock(&self.workers);
        for record in self.store.load()? {
            self.employ(&mut workers, record);
        }
        Ok(())
    }

    /// Follows the list and delivers the reports, forever.
    pub async fn run(self: Arc<Self>) {
        tokio::join!(self.follow(), self.deliver());
    }

    async fn follow(self: &Arc<Self>) {
        let mut seen = None;
        let mut wait = RETRY;
        loop {
            match self.control.sandboxes(seen).await {
                Ok(list) => {
                    wait = RETRY;
                    if seen == Some(list.revision) {
                        continue;
                    }
                    if seen.is_none() {
                        self.remove_strangers(&list).await;
                    }
                    seen = Some(list.revision);
                    self.sync(list.sandboxes);
                }
                Err(e) => {
                    note(&format!("sandboxes: {e}"));
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(RETRY_MAX);
                }
            }
        }
    }

    /// Hands each wish to its worker. A sandbox the control plane forgot is removed.
    pub fn sync(self: &Arc<Self>, wanted: Vec<SandboxSpec>) {
        let mut workers = lock(&self.workers);
        let listed: HashSet<&str> = wanted.iter().map(|s| s.id.as_str()).collect();
        for (id, worker) in workers.iter() {
            if !listed.contains(id.as_str()) {
                worker.wish.send_if_modified(|spec| {
                    let running = spec.target != SandboxTarget::Removed;
                    spec.target = SandboxTarget::Removed;
                    running
                });
            }
        }
        for spec in wanted {
            if let Err(e) = check_id("sandbox", &spec.id) {
                note(&e.to_string());
                continue;
            }
            if let Some(worker) = workers.get(&spec.id) {
                worker.wish.send_if_modified(|now| {
                    let newer = spec.epoch >= now.epoch && spec != *now;
                    if newer {
                        *now = spec;
                    }
                    newer
                });
            } else if let Some(slot) = free_slot(&workers) {
                self.employ(&mut workers, Record::new(spec, slot));
            } else {
                note(&format!("sandbox {}: no network left for it", spec.id));
            }
        }
    }

    /// Starts the worker of `record`.
    fn employ(self: &Arc<Self>, workers: &mut HashMap<String, Worker>, record: Record) {
        let (wish, wishes) = watch::channel(record.spec.clone());
        let slot = record.slot;
        workers.insert(record.spec.id.clone(), Worker { wish, slot });
        tokio::spawn(worker::work(Arc::clone(self), record, wishes));
    }

    /// Containers no list and no record names: what a lost data folder leaves.
    async fn remove_strangers(&self, list: &SandboxList) {
        let all = match self.host.list().await {
            Ok(all) => all,
            Err(e) => return note(&format!("sandboxes: {e}")),
        };
        for id in all {
            let known = lock(&self.workers).contains_key(&id);
            if known || list.sandboxes.iter().any(|s| s.id == id) {
                continue;
            }
            note(&format!("sandbox {id}: nobody knows it, removing it"));
            if let Err(e) = self.host.remove(&id, 0).await {
                note(&format!("sandbox {id}: {e}"));
            }
        }
    }

    /// Its worker is done: nothing is left of it here.
    fn dismiss(&self, id: &str) {
        lock(&self.workers).remove(id);
    }

    fn report(&self, report: SandboxReport) {
        lock(&self.outbox).insert(report.id.clone(), report);
        self.news.notify_one();
    }

    async fn deliver(&self) {
        let mut wait = RETRY;
        loop {
            let batch: Vec<SandboxReport> =
                lock(&self.outbox).values().take(REPORTS).cloned().collect();
            if batch.is_empty() {
                self.news.notified().await;
                continue;
            }
            match self.control.report_sandboxes(&batch).await {
                // One it refuses would hold the others forever.
                Err(e @ AgentError::Control(_)) => {
                    note(&format!("sandbox reports refused: {e}"));
                    self.delivered(&batch);
                    tokio::time::sleep(RETRY).await;
                }
                Err(e) => {
                    note(&format!("sandbox reports: {e}"));
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(RETRY_MAX);
                }
                Ok(()) => {
                    wait = RETRY;
                    self.delivered(&batch);
                }
            }
        }
    }

    /// Forgets the reports of `batch`, but not newer ones.
    fn delivered(&self, batch: &[SandboxReport]) {
        let mut outbox = lock(&self.outbox);
        for sent in batch {
            if outbox.get(&sent.id) == Some(sent) {
                outbox.remove(&sent.id);
            }
        }
    }

    /// The newest lines of a sandbox's output; `None` when there is no such sandbox here.
    pub fn logs(&self, id: &str, tail: u32) -> Option<Vec<LogLine>> {
        let here = lock(&self.workers).contains_key(id);
        here.then(|| self.host.logs(id, tail))
    }
}

fn free_slot(workers: &HashMap<String, Worker>) -> Option<u16> {
    let used: HashSet<u16> = workers.values().map(|w| w.slot).collect();
    (0..SANDBOX_SLOTS).find(|slot| !used.contains(slot))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
