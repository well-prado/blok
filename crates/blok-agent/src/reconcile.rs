//! The reconciler drives the host toward the ledger's `HostConfig`, every few seconds and on change:
//! mesh and firewall, then instances (env fetched at start), health, the edge, drains, removals.
//!
//! The order is what keeps requests from failing during a rolling update: a local upstream reaches
//! the edge only once its instance answered `healthPath`, and a draining instance (already out of the
//! config's upstreams) is stopped only after the edge without it was applied and the drain elapsed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_cloud_core::types::{
    CertRef, EdgeConfig, FirewallConfig, HostConfig, InstanceSpec, InstanceState, InstanceStatus,
    InstanceTarget, SleepSpec, WireguardConfig,
};
use tokio::sync::{Mutex, watch};

use crate::control::Control;
use crate::edge::{Edge, GateSpec, HostTraffic};
use crate::mesh::Mesh;
use crate::render::EdgeCert;
use crate::runtime::{Runtime, render_env_file};
use crate::saved::{Saved, cert_name, env_name};
use crate::sleep::{FREEZE_TOKEN, Phase, Sleeper};
use crate::{AgentError, Result, note};

/// How the reconciler runs.
#[derive(Debug, Clone)]
pub struct ReconcilerOptions {
    /// The address instances listen on and are probed at (the host's mesh address).
    pub bind: String,
    /// How long a draining instance keeps running before `SIGTERM` (30 s).
    pub drain: Duration,
    /// Where instance env files go (`0600`, on tmpfs on a host).
    pub env_dir: PathBuf,
    /// Where certificate chains and keys go (`0600`, on tmpfs on a host).
    pub cert_dir: PathBuf,
    /// How long a started instance may fail its health probe before it counts as unhealthy.
    pub start_grace: Duration,
    /// An app with work due sooner than this is not put to sleep (30 s).
    pub worth_sleeping: Duration,
}

impl ReconcilerOptions {
    /// Options with env files in `run_dir/env` and certificates in `run_dir/certs`.
    pub fn new(bind: &str, run_dir: impl Into<PathBuf>) -> Self {
        let run_dir: PathBuf = run_dir.into();
        Self {
            bind: bind.to_owned(),
            drain: Duration::from_secs(30),
            env_dir: run_dir.join("env"),
            cert_dir: run_dir.join("certs"),
            start_grace: Duration::from_mins(2),
            worth_sleeping: crate::sleep::WORTH_IT,
        }
    }
}

#[derive(Debug, Clone)]
struct Tracked {
    spec: InstanceSpec,
    state: InstanceState,
    restarts: u32,
    running: bool,
    started_at: Instant,
    drain_since: Option<Instant>,
}

/// The edge's config, its certificates' versions and its gates.
type EdgeApplied = (EdgeConfig, Vec<(String, u64)>, Vec<GateSpec>);

impl Tracked {
    fn new(spec: &InstanceSpec, state: InstanceState, restarts: u32, running: bool) -> Self {
        Self {
            spec: spec.clone(),
            state,
            restarts,
            running,
            started_at: Instant::now(),
            drain_since: None,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    tracked: BTreeMap<String, Tracked>,
    certs: HashMap<String, (u64, EdgeCert)>,
    edge_applied: Option<EdgeApplied>,
    mesh_applied: Option<(Option<WireguardConfig>, Option<FirewallConfig>)>,
    /// What the last deletion of old images kept.
    images_kept: Option<BTreeSet<String>>,
    generation: u64,
    errors: Vec<String>,
    /// The control plane did not answer in this pass: the rest of it does not wait for it again.
    away: bool,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Drives one host toward its config.
pub struct Reconciler {
    runtime: Arc<dyn Runtime>,
    edge: Arc<dyn Edge>,
    mesh: Arc<dyn Mesh>,
    control: Arc<dyn Control>,
    opts: ReconcilerOptions,
    http: reqwest::Client,
    saved: Option<Saved>,
    /// Instances that may sleep, where the edge has gates.
    sleeper: Option<Arc<Sleeper>>,
    state: Mutex<State>,
}

impl std::fmt::Debug for Reconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reconciler")
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

/// Identity of a running instance: a change in any of these restarts it.
fn same_run(a: &InstanceSpec, b: &InstanceSpec) -> bool {
    a.image == b.image
        && a.release == b.release
        && a.env_version == b.env_version
        && a.port == b.port
        && a.mem_mb == b.mem_mb
        && a.cpu.to_bits() == b.cpu.to_bits()
}

impl Reconciler {
    pub fn new(
        runtime: Arc<dyn Runtime>,
        edge: Arc<dyn Edge>,
        mesh: Arc<dyn Mesh>,
        control: Arc<dyn Control>,
        opts: ReconcilerOptions,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| crate::AgentError::Runtime(e.to_string()))?;
        let sleeper = edge
            .gates()
            .map(|gates| {
                Sleeper::new(
                    Arc::clone(&runtime),
                    gates,
                    &opts.bind,
                    opts.env_dir.clone(),
                )
            })
            .transpose()?
            .map(|s| Arc::new(s.worth(opts.worth_sleeping)));
        Ok(Self {
            runtime,
            sleeper,
            edge,
            mesh,
            control,
            opts,
            http,
            saved: None,
            state: Mutex::new(State::default()),
        })
    }

    /// Keeps sealed copies in `saved`, to start apps while the control plane is away.
    #[must_use]
    pub fn with_saved(mut self, saved: Saved) -> Self {
        self.saved = Some(saved);
        self
    }

    /// What `fetch` gives, or the copy kept of it ([`Saved::or_saved`]).
    async fn or_saved<T>(
        &self,
        away: &mut bool,
        name: &str,
        fetch: impl Future<Output = Result<T>> + Send,
    ) -> Result<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + Sync,
    {
        let fetched = if *away {
            Err(AgentError::Unreachable("it did not answer just now".into()))
        } else {
            fetch.await
        };
        *away |= matches!(fetched, Err(AgentError::Unreachable(_)));
        match &self.saved {
            Some(saved) => saved.or_saved(name, fetched).await,
            None => fetched,
        }
    }

    /// Drops the copies this config no longer needs.
    fn retain_saved(&self, cfg: &HostConfig, errors: &mut Vec<String>) {
        let Some(saved) = &self.saved else { return };
        let envs = cfg.instances.iter().map(|s| env_name(&s.id, s.env_version));
        let certs = cfg.edge.certs.iter().map(|c| cert_name(&c.id, c.version));
        if let Err(e) = saved.retain(&envs.chain(certs).collect()) {
            errors.push(format!("saved copies: {e}"));
        }
    }

    /// Deletes the app images this config no longer needs, once per config; not in a pass where
    /// something failed, which may still need one of them.
    async fn remove_images(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        let Some(keep) = cfg.images_in_use() else {
            return;
        };
        if !errors.is_empty() || st.images_kept.as_ref() == Some(&keep) {
            return;
        }
        match self.runtime.remove_images(&keep).await {
            Ok(()) => st.images_kept = Some(keep),
            Err(e) => errors.push(format!("old images: {e}")),
        }
    }

    /// The runtime (log requests read it).
    pub fn runtime(&self) -> &Arc<dyn Runtime> {
        &self.runtime
    }

    /// One pass toward `cfg`. Failures of one part are kept for the inventory and retried on the
    /// next pass; the other parts still go on.
    pub async fn reconcile(&self, cfg: &HostConfig) {
        let mut st = self.state.lock().await;
        let mut errors = Vec::new();
        st.away = false;
        if let Some(sleeper) = &self.sleeper {
            sleeper.sync(&cfg.instances);
        }
        self.apply_mesh(&mut st, cfg, &mut errors).await;
        self.ensure_running(&mut st, cfg, &mut errors).await;
        self.probe(&mut st).await;
        self.apply_edge(&mut st, cfg, &mut errors).await;
        self.drain(&mut st, cfg, &mut errors).await;
        self.remove_absent(&mut st, cfg, &mut errors).await;
        self.retain_saved(cfg, &mut errors);
        self.remove_images(&mut st, cfg, &mut errors).await;
        if st.generation != cfg.generation {
            note(&format!("applied generation {}", cfg.generation));
        }
        for e in errors.iter().filter(|e| !st.errors.contains(e)) {
            note(e);
        }
        st.generation = cfg.generation;
        st.errors = errors;
    }

    /// Runs [`Self::reconcile`] every `every` and whenever the config changes, until the sender
    /// side of `config` is dropped.
    pub async fn run(
        self: Arc<Self>,
        mut config: watch::Receiver<Option<HostConfig>>,
        every: Duration,
    ) {
        // Beside the passes: a wake never waits for one that pulls an image.
        let _sleeps = self
            .sleeper
            .clone()
            .map(|s| AbortOnDrop(tokio::spawn(s.run())));
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                changed = config.changed() => if changed.is_err() { return },
            }
            let cfg = config.borrow_and_update().clone();
            if let Some(cfg) = cfg {
                self.reconcile(&cfg).await;
            }
        }
    }

    /// The generation of the last pass.
    pub async fn applied_generation(&self) -> u64 {
        self.state.lock().await.generation
    }

    /// The errors of the last pass, joined (or `None`).
    pub async fn last_error(&self) -> Option<String> {
        let st = self.state.lock().await;
        (!st.errors.is_empty()).then(|| st.errors.join("; "))
    }

    async fn apply_mesh(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        let want = (cfg.wireguard.clone(), cfg.firewall.clone());
        if st.mesh_applied.as_ref() == Some(&want) {
            return;
        }
        match self.mesh.apply(want.0.as_ref(), want.1.as_ref()).await {
            Ok(()) => st.mesh_applied = Some(want),
            Err(e) => errors.push(format!("mesh: {e}")),
        }
    }

    async fn ensure_running(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        for spec in cfg
            .instances
            .iter()
            .filter(|s| s.state == InstanceTarget::Running)
        {
            // Back from draining (a cancelled rollout): serve it again.
            if let Some(t) = st.tracked.get_mut(&spec.id)
                && t.drain_since.is_some()
            {
                t.drain_since = None;
                t.state = InstanceState::Starting;
            }
            let nap = match &self.sleeper {
                Some(sleeper) => sleeper.consider(spec).await,
                None => None,
            };
            // Held until it started, so a wake does not start it too.
            let mut phase = match &nap {
                Some(nap) => Some(nap.lock().await),
                None => None,
            };
            let asleep = matches!(phase.as_deref(), Some(Phase::Asleep(_)));
            if asleep && !st.tracked.contains_key(&spec.id) {
                // Frozen before this agent started: it sleeps on.
                let tracked = Tracked::new(spec, InstanceState::Healthy, 0, true);
                st.tracked.insert(spec.id.clone(), tracked);
            }
            let (restart, restarts) = match st.tracked.get(&spec.id) {
                Some(t) if t.running && asleep && same_run(&t.spec, spec) => continue,
                Some(t) if t.running && same_run(&t.spec, spec) => {
                    match self.runtime.is_running(&spec.id).await {
                        Ok(true) => continue,
                        Ok(false) => (true, t.restarts + 1),
                        Err(e) => {
                            errors.push(format!("{}: {e}", spec.id));
                            continue;
                        }
                    }
                }
                Some(t) => (t.running, t.restarts),
                None => (false, 0),
            };
            if restart {
                note(&format!("restarting {} ({})", spec.id, spec.release));
            }
            if let Some(phase) = phase.as_deref_mut() {
                *phase = Phase::Starting;
            }
            let started = self.start_instance(&mut st.away, spec, nap.is_some()).await;
            let running = match started {
                Ok(()) => true,
                Err(e) => {
                    errors.push(format!("start {}: {e}", spec.id));
                    false
                }
            };
            let tracked = Tracked::new(spec, InstanceState::Starting, restarts, running);
            st.tracked.insert(spec.id.clone(), tracked);
        }
    }

    async fn start_instance(
        &self,
        away: &mut bool,
        spec: &InstanceSpec,
        may_sleep: bool,
    ) -> Result<()> {
        crate::check_id("instance", &spec.id)?;
        let name = env_name(&spec.id, spec.env_version);
        let fetch = self.control.instance_env(&spec.id);
        let mut env = self.or_saved(away, &name, fetch).await?;
        let mut spec = spec.clone();
        match &self.sleeper {
            Some(sleeper) if may_sleep => {
                // Also for one whose config lost `sleep`: it stays as it was started.
                spec.sleep = spec.sleep.or(Some(SleepSpec { after_secs: 0 }));
                env.insert(FREEZE_TOKEN.to_owned(), sleeper.token(&spec.id));
            }
            _ => spec.sleep = None,
        }
        let file = self.opts.env_dir.join(format!("{}.env", spec.id));
        crate::fsutil::private_dir(&self.opts.env_dir)?;
        crate::fsutil::write_secret(&file, render_env_file(&env)?.as_bytes())?;
        self.runtime
            .start(&spec, &self.opts.bind, Some(&file))
            .await
    }

    async fn probe(&self, st: &mut State) {
        let checks = st
            .tracked
            .values()
            .filter(|t| t.running && t.drain_since.is_none())
            .filter_map(|t| {
                let nap = self.sleeper.as_ref().and_then(|s| s.nap(&t.spec.id));
                // One that sleeps, or is on its way, is well; a probe would keep it from it.
                let lock = match &nap {
                    Some(nap) => Some(
                        nap.try_lock()
                            .filter(|p| !matches!(**p, Phase::Asleep(_)))?,
                    ),
                    None => None,
                };
                let address = nap.map_or_else(
                    || format!("{}:{}", self.opts.bind, t.spec.port),
                    |nap| nap.address().to_owned(),
                );
                let url = format!("http://{address}{}", t.spec.health_path);
                let id = t.spec.id.clone();
                let http = self.http.clone();
                Some(async move {
                    let _lock = lock;
                    let ok = http
                        .get(url)
                        .send()
                        .await
                        .is_ok_and(|r| r.status().is_success());
                    (id, ok)
                })
            });
        let results = futures::future::join_all(checks).await;
        for (id, ok) in results {
            if let Some(t) = st.tracked.get_mut(&id) {
                t.state = match (ok, t.state) {
                    (true, _) => InstanceState::Healthy,
                    (false, InstanceState::Starting)
                        if t.started_at.elapsed() < self.opts.start_grace =>
                    {
                        InstanceState::Starting
                    }
                    (false, _) => InstanceState::Unhealthy,
                };
            }
        }
    }

    /// The config's edge, less the local upstreams whose instance is not healthy yet (unless that
    /// would leave a route with none).
    fn effective_edge(&self, st: &State, cfg: &HostConfig) -> EdgeConfig {
        let not_ready: BTreeSet<String> = st
            .tracked
            .values()
            .filter(|t| t.state != InstanceState::Healthy)
            .map(|t| format!("{}:{}", self.opts.bind, t.spec.port))
            .collect();
        let mut edge = cfg.edge.clone();
        for route in &mut edge.routes {
            let ready: Vec<String> = route
                .upstreams
                .iter()
                .filter(|u| !not_ready.contains(*u))
                .cloned()
                .collect();
            if !ready.is_empty() {
                route.upstreams = ready;
            }
        }
        edge
    }

    async fn refresh_certs(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        st.certs
            .retain(|id, _| cfg.edge.certs.iter().any(|c| &c.id == id));
        for cert in &cfg.edge.certs {
            if st
                .certs
                .get(&cert.id)
                .is_some_and(|(v, _)| *v == cert.version)
            {
                continue;
            }
            match self.fetch_cert(&mut st.away, cert).await {
                Ok(ec) => {
                    st.certs.insert(cert.id.clone(), (cert.version, ec));
                }
                Err(e) => errors.push(format!("cert {}: {e}", cert.id)),
            }
        }
    }

    /// Fetches a certificate and writes its chain and key `0600` (never into the ledger).
    async fn fetch_cert(&self, away: &mut bool, cert: &CertRef) -> Result<EdgeCert> {
        let id = &cert.id;
        crate::check_id("cert", id)?;
        let name = cert_name(id, cert.version);
        let bundle = self.or_saved(away, &name, self.control.cert(id)).await?;
        crate::fsutil::private_dir(&self.opts.cert_dir)?;
        let chain_file = self.opts.cert_dir.join(format!("{id}.crt.pem"));
        let key_file = self.opts.cert_dir.join(format!("{id}.key.pem"));
        crate::fsutil::write_secret(&chain_file, bundle.chain_pem.as_bytes())?;
        crate::fsutil::write_secret(&key_file, bundle.key_pem.as_bytes())?;
        Ok(EdgeCert {
            id: id.to_owned(),
            hostnames: cert.hostnames.clone(),
            chain_file,
            key_file,
        })
    }

    async fn apply_edge(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        self.refresh_certs(st, cfg, errors).await;
        let edge = self.effective_edge(st, cfg);
        let mut versions: Vec<(String, u64)> = st
            .certs
            .iter()
            .map(|(id, (v, _))| (id.clone(), *v))
            .collect();
        versions.sort();
        let gates = self.sleeper.as_ref().map(|s| s.gates()).unwrap_or_default();
        let want = (edge, versions, gates);
        if st.edge_applied.as_ref() == Some(&want) && self.edge.holds_config().await {
            errors.extend(self.edge.problems());
            return;
        }
        let certs: Vec<EdgeCert> = st.certs.values().map(|(_, c)| c.clone()).collect();
        match self.edge.apply(&want.0, &certs, &want.2).await {
            Ok(()) => {
                st.edge_applied = Some(want);
                errors.extend(self.edge.problems());
            }
            Err(e) => errors.push(format!("edge: {e}")),
        }
    }

    async fn drain(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        // Draining starts only once the edge without the instance is applied.
        if st.edge_applied.is_none() {
            return;
        }
        for spec in cfg
            .instances
            .iter()
            .filter(|s| s.state == InstanceTarget::Draining)
        {
            let t = match st.tracked.get(&spec.id) {
                Some(t) => t.clone(),
                None => self.adopt_draining(spec).await,
            };
            let since = t.drain_since.unwrap_or_else(Instant::now);
            let mut t = Tracked {
                drain_since: Some(since),
                ..t
            };
            if !t.running {
                t.state = InstanceState::Stopped;
            } else if since.elapsed() >= self.opts.drain {
                match self.stop_instance(&spec.id).await {
                    Ok(()) => {
                        t.running = false;
                        t.state = InstanceState::Stopped;
                    }
                    Err(e) => errors.push(format!("stop {}: {e}", spec.id)),
                }
            } else {
                t.state = InstanceState::Draining;
            }
            st.tracked.insert(spec.id.clone(), t);
        }
    }

    /// A draining instance the agent does not track (it restarted mid-drain).
    async fn adopt_draining(&self, spec: &InstanceSpec) -> Tracked {
        let running = self.runtime.is_running(&spec.id).await.unwrap_or(false);
        Tracked::new(spec, InstanceState::Draining, 0, running)
    }

    async fn stop_instance(&self, id: &str) -> Result<()> {
        note(&format!("stopping {id}"));
        let nap = self.sleeper.as_ref().and_then(|s| s.nap(id));
        let mut phase = match &nap {
            Some(nap) => Some(nap.lock().await),
            None => None,
        };
        if let Some(phase) = phase.as_deref_mut() {
            *phase = Phase::Starting;
        }
        self.runtime.stop(id).await?;
        let file = self.opts.env_dir.join(format!("{id}.env"));
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    async fn remove_absent(&self, st: &mut State, cfg: &HostConfig, errors: &mut Vec<String>) {
        let wanted: BTreeSet<&str> = cfg.instances.iter().map(|s| s.id.as_str()).collect();
        let mut held: BTreeSet<String> = st
            .tracked
            .values()
            .filter(|t| t.running)
            .map(|t| t.spec.id.clone())
            .collect();
        match self.runtime.list().await {
            Ok(list) => held.extend(list),
            Err(e) => errors.push(format!("list instances: {e}")),
        }
        for id in held.iter().filter(|id| !wanted.contains(id.as_str())) {
            if let Err(e) = self.stop_instance(id).await {
                errors.push(format!("stop {id}: {e}"));
            }
        }
        st.tracked.retain(|id, _| wanted.contains(id.as_str()));
    }

    /// The inventory's instances, with CPU and memory from the runtime and load from the edge.
    pub async fn statuses(&self) -> Vec<InstanceStatus> {
        let stats = self.runtime.stats().await;
        let load = self.edge.upstream_load().await;
        let st = self.state.lock().await;
        st.tracked
            .values()
            .map(|t| {
                let asleep = self.sleeper.as_ref().is_some_and(|s| s.asleep(&t.spec.id));
                let s = stats.get(&t.spec.id).copied().unwrap_or_default();
                let l = load
                    .get(&format!("{}:{}", self.opts.bind, t.spec.port))
                    .copied()
                    .unwrap_or_default();
                InstanceStatus {
                    id: t.spec.id.clone(),
                    app: t.spec.app.clone(),
                    release: t.spec.release.clone(),
                    state: match t.state {
                        InstanceState::Healthy if asleep => InstanceState::Asleep,
                        other => other,
                    },
                    restarts: t.restarts,
                    cpu_pct: s.cpu_pct,
                    mem_mb: s.mem_mb,
                    inflight: l.inflight,
                    rps: l.rps,
                }
            })
            .collect()
    }

    /// What the edge answered for each host since it started.
    pub async fn host_traffic(&self) -> Option<Vec<HostTraffic>> {
        self.edge.host_traffic().await
    }

    /// CPU and memory reserved by the instances running now (the planner's `used*`).
    pub async fn reserved(&self) -> (f64, u64) {
        let st = self.state.lock().await;
        st.tracked
            .values()
            .filter(|t| t.running)
            .fold((0.0, 0), |(c, m), t| (c + t.spec.cpu, m + t.spec.mem_mb))
    }
}
