//! The agent: the heartbeat (one request in flight, every `nextHeartbeatMs`, 10 s by default) that
//! sends the inventory, stores a newer config in the ledger, hands it to the reconciler and answers
//! log requests.

use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use blok_cloud_core::types::{
    AppTraffic, HeartbeatReply, HistoryQuery, HostConfig, Inventory, LogRequest, Resources,
    WIRE_VERSION,
};
use tokio::sync::watch;

use crate::builds::Builder;
use crate::control::Control;
use crate::history::History;
use crate::jobs::Jobs;
use crate::ledger::{Ledger, Stored};
use crate::reboot::Machine;
use crate::reconcile::Reconciler;
use crate::runtime::now_rfc3339;
use crate::sandbox::Sandboxes;
use crate::traffic::Traffic;
use crate::{AgentError, Result, note};

/// The default heartbeat interval.
pub const HEARTBEAT: Duration = Duration::from_secs(10);

/// One agent on one host.
pub struct Agent {
    host_id: String,
    data_dir: PathBuf,
    ledger: Arc<Ledger>,
    reconciler: Arc<Reconciler>,
    builder: Option<Arc<Builder>>,
    jobs: Option<Arc<Jobs>>,
    sandboxes: Option<Arc<Sandboxes>>,
    history: Option<Arc<History>>,
    machine: Option<Machine>,
    traffic: StdMutex<Traffic>,
    control: Arc<dyn Control>,
    config: watch::Sender<Option<HostConfig>>,
    last_error: StdMutex<Option<String>>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("host_id", &self.host_id)
            .finish_non_exhaustive()
    }
}

impl Agent {
    /// An agent serving the ledger's config from the start.
    pub fn new(
        host_id: &str,
        data_dir: PathBuf,
        ledger: Arc<Ledger>,
        reconciler: Arc<Reconciler>,
        builder: Option<Arc<Builder>>,
        control: Arc<dyn Control>,
    ) -> Self {
        let (config, _) = watch::channel(ledger.current());
        Self {
            host_id: host_id.to_owned(),
            data_dir,
            ledger,
            reconciler,
            builder,
            jobs: None,
            sandboxes: None,
            history: None,
            machine: None,
            traffic: StdMutex::default(),
            control,
            config,
            last_error: StdMutex::new(None),
        }
    }

    /// Runs the config's one-off commands with `jobs`.
    #[must_use]
    pub fn with_jobs(mut self, jobs: Arc<Jobs>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Answers log requests for sandboxes too.
    #[must_use]
    pub fn with_sandboxes(mut self, sandboxes: Arc<Sandboxes>) -> Self {
        self.sandboxes = Some(sandboxes);
        self
    }

    /// Answers log requests for a past period from `history`.
    #[must_use]
    pub fn with_history(mut self, history: Arc<History>) -> Self {
        self.history = Some(history);
        self
    }

    /// Reports `machine`'s boot, and reboots it when the config asks.
    #[must_use]
    pub fn with_machine(mut self, machine: Machine) -> Self {
        self.machine = Some(machine);
        self
    }

    /// The last minutes of each app's requests; `None` while no edge counts them. A reading the edge did
    /// not answer is made up by the next.
    async fn traffic(&self) -> Option<Vec<AppTraffic>> {
        let read = self.reconciler.host_traffic().await;
        let config = self.ledger.current();
        let mut traffic = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(hosts), Some(config)) = (read, config) {
            traffic.read(chrono::Utc::now(), &hosts, &config.edge.routes);
        }
        traffic.counted().then(|| traffic.minutes())
    }

    /// Hands the config's builds and jobs on; what already runs is left alone.
    fn sync_work(&self, cfg: &HostConfig) {
        if let Some(b) = &self.builder {
            b.sync(&cfg.builds);
        }
        if let Some(j) = &self.jobs {
            j.sync(&cfg.jobs);
        }
    }

    /// The config stream the reconciler follows.
    pub fn subscribe(&self) -> watch::Receiver<Option<HostConfig>> {
        self.config.subscribe()
    }

    pub fn ledger(&self) -> &Arc<Ledger> {
        &self.ledger
    }

    pub fn reconciler(&self) -> &Arc<Reconciler> {
        &self.reconciler
    }

    /// What the next heartbeat sends.
    pub async fn inventory(&self) -> Inventory {
        let (used_cpu, used_mem_mb) = self.reconciler.reserved().await;
        let own = self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let error = match (own, self.reconciler.last_error().await) {
            (Some(a), Some(b)) => Some(format!("{a}; {b}")),
            (a, b) => a.or(b),
        };
        Inventory {
            version: WIRE_VERSION,
            host_id: self.host_id.clone(),
            agent_version: crate::AGENT_VERSION.to_owned(),
            generation_applied: self.reconciler.applied_generation().await,
            collected_at: now_rfc3339(),
            resources: Resources {
                cpu: crate::sysinfo::cpus(),
                mem_mb: crate::sysinfo::mem_mb(),
                disk_gb: crate::sysinfo::disk_gb(&self.data_dir),
                used_cpu,
                used_mem_mb,
            },
            instances: self.reconciler.statuses().await,
            builds: self
                .builder
                .as_ref()
                .map(|b| b.statuses())
                .unwrap_or_default(),
            jobs: self.jobs.as_ref().map(|j| j.statuses()).unwrap_or_default(),
            traffic: self.traffic().await,
            logs: self.history.as_ref().map(|h| h.status()),
            boot: self.machine.as_ref().and_then(Machine::status),
            error,
        }
    }

    /// One heartbeat: send the inventory, apply the answer. Answers when to send the next one.
    pub async fn heartbeat_once(&self) -> Result<Duration> {
        let inventory = self.inventory().await;
        let reply = self.control.heartbeat(&inventory).await?;
        let next = next_interval(&reply);
        if let Some(cfg) = reply.config {
            let outcome = self.accept(cfg);
            self.set_error(outcome.err());
        }
        for request in reply.log_requests {
            if let Err(e) = self.answer_logs(&request).await {
                note(&format!("log request {}: {e}", request.id));
            }
        }
        // Last: the answers above are sent before the host goes.
        if let (Some(machine), Some(cfg)) = (&self.machine, self.ledger.current())
            && let Err(e) = machine.follow(&cfg).await
        {
            self.set_error(Some(e));
        }
        Ok(next)
    }

    /// What the next heartbeats say went wrong here; `None` clears it.
    fn set_error(&self, error: Option<AgentError>) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = error.map(|e| e.to_string());
    }

    /// Stores a config in the ledger and hands it on when it is newer. A lower generation is
    /// refused; the config being served does not change.
    pub fn accept(&self, cfg: HostConfig) -> Result<Stored> {
        if cfg.host_id != self.host_id {
            return Err(AgentError::Invalid(format!(
                "config for host {} refused: this is {}",
                cfg.host_id, self.host_id
            )));
        }
        let stored = self.ledger.store(&cfg)?;
        if stored == Stored::Newer {
            self.sync_work(&cfg);
            self.config.send_replace(Some(cfg));
        }
        Ok(stored)
    }

    async fn answer_logs(&self, request: &LogRequest) -> Result<()> {
        if let Some(query) = request.history.clone() {
            return self.answer_history(&request.id, query).await;
        }
        crate::check_id("instance", &request.instance)?;
        let tail = request.tail.min(10_000);
        let sandboxes = self.sandboxes.as_ref();
        let of_sandbox = sandboxes.and_then(|s| s.logs(&request.instance, tail));
        let lines = if let Some(lines) = of_sandbox {
            lines
        } else {
            let runtime = self.reconciler.runtime();
            runtime.logs(&request.instance, tail).await?
        };
        self.control.post_logs(&request.id, &lines).await
    }

    async fn answer_history(&self, request: &str, query: HistoryQuery) -> Result<()> {
        crate::check_id("app", &query.app)?;
        let Some(history) = self.history.clone() else {
            return Err(AgentError::Invalid("this host keeps no log lines".into()));
        };
        let page = tokio::task::spawn_blocking(move || history.page(&query))
            .await
            .map_err(|e| AgentError::Runtime(e.to_string()))??;
        self.control.post_history(request, &page).await
    }

    /// Heartbeats forever, one at a time. A failed one is retried after the same interval.
    pub async fn heartbeat_loop(self: Arc<Self>) {
        if let Some(cfg) = self.ledger.current() {
            self.sync_work(&cfg);
        }
        let mut wait = Duration::ZERO;
        loop {
            tokio::time::sleep(wait).await;
            wait = match self.heartbeat_once().await {
                Ok(next) => next,
                Err(e) => {
                    note(&format!("heartbeat: {e}"));
                    HEARTBEAT
                }
            };
        }
    }
}

/// `nextHeartbeatMs`, kept between 1 s and 5 min (10 s when absent).
fn next_interval(reply: &HeartbeatReply) -> Duration {
    reply.next_heartbeat_ms.map_or(HEARTBEAT, |ms| {
        Duration::from_millis(ms.clamp(1_000, 300_000))
    })
}
