//! Instances that sleep (CLOUD-263, ADR 0058). An instance with `sleep` in its config is reached
//! through a gate of the edge. Once it got no request for `afterSecs` the [`Sleeper`] shuts the gate,
//! asks the app to get ready (`POST /__blok/freeze`, which refuses while it works) and freezes it to
//! disk. A request that comes meanwhile waits at the gate: the instance is restored, or started
//! from nothing when that fails, and the gate opens. The next run, job or cron due wakes it too.
//!
//! Each instance has one lock ([`Nap`]), held over a whole freeze, wake or restart, so the
//! reconciler never starts again an instance that is asleep on purpose.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use blok_cloud_core::types::{InstanceSpec, InstanceTarget};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::edge::{GateSpec, GateState, Gates};
use crate::runtime::{Frozen, Runtime, parse_env_file};
use crate::{AgentError, Result, note};

/// The app's side of a freeze reads its token here (ADR 0057).
pub const FREEZE_TOKEN: &str = "BLOK_FREEZE_TOKEN";
/// A sleep shorter than this is not worth its freeze.
pub(crate) const WORTH_IT: Duration = Duration::from_secs(30);
/// Woken this much before its next work is due.
const EARLY: Duration = Duration::from_secs(1);
/// After the app said it is busy, or a freeze failed.
const TRY_AGAIN: Duration = Duration::from_secs(15);
/// After the app turned out to have no freeze route (a BLOK from before it).
const NOT_ABLE: Duration = Duration::from_hours(1);
/// How long a restored instance has to answer before it is started from nothing.
const RESTORED_WITHIN: Duration = Duration::from_secs(5);
const EDGE_START: Duration = Duration::from_secs(3);
const HELD_WAIT: Duration = Duration::from_secs(25);
/// What woke an instance, when a request did.
const REQUEST: &str = "a request";
const TICK: Duration = Duration::from_secs(1);

/// Where an instance is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Started, and has not answered its health path since.
    Starting,
    Awake,
    Asleep(Frozen),
}

/// One instance that may sleep.
#[derive(Debug)]
pub struct Nap {
    id: String,
    health_path: String,
    /// The gate's address, as the routes name the instance.
    listen: String,
    /// Where the instance itself answers.
    address: String,
    phase: Arc<Mutex<Phase>>,
    wish: StdMutex<Wish>,
}

/// What the config says now, and when to try.
#[derive(Debug, Clone, Copy)]
struct Wish {
    /// `None`: it stays awake (it drains, or its config lost `sleep`).
    after: Option<Duration>,
    not_before: Instant,
}

impl Nap {
    fn wish(&self) -> std::sync::MutexGuard<'_, Wish> {
        self.wish.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait(&self, time: Duration) {
        self.wish().not_before = Instant::now() + time;
    }

    /// The instance's lock: a freeze or a wake under way ends first.
    pub async fn lock(&self) -> OwnedMutexGuard<Phase> {
        Arc::clone(&self.phase).lock_owned().await
    }

    /// Its lock, unless a freeze or a wake is under way.
    pub fn try_lock(&self) -> Option<OwnedMutexGuard<Phase>> {
        Arc::clone(&self.phase).try_lock_owned().ok()
    }

    /// Where the instance itself answers.
    pub fn address(&self) -> &str {
        &self.address
    }
}

/// Puts instances to sleep and wakes them.
pub struct Sleeper {
    runtime: Arc<dyn Runtime>,
    gates: Arc<dyn Gates>,
    bind: String,
    env_dir: PathBuf,
    http: reqwest::Client,
    worth_it: Duration,
    naps: StdMutex<BTreeMap<String, Arc<Nap>>>,
}

impl std::fmt::Debug for Sleeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sleeper")
            .field("bind", &self.bind)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prepared {
    next_at: Option<DateTime<Utc>>,
    #[serde(default)]
    next_cron_at: Option<DateTime<Utc>>,
}

impl Sleeper {
    pub fn new(
        runtime: Arc<dyn Runtime>,
        gates: Arc<dyn Gates>,
        bind: &str,
        env_dir: PathBuf,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            // A connection kept open would be in the frozen image.
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|e| AgentError::Runtime(e.to_string()))?;
        Ok(Self {
            runtime,
            gates,
            bind: bind.to_owned(),
            env_dir,
            http,
            worth_it: WORTH_IT,
            naps: StdMutex::default(),
        })
    }

    /// The shortest sleep worth a freeze (30 s).
    #[must_use]
    pub fn worth(mut self, time: Duration) -> Self {
        self.worth_it = time;
        self
    }

    fn naps(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Nap>>> {
        self.naps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> Vec<Arc<Nap>> {
        self.naps().values().cloned().collect()
    }

    pub fn nap(&self, instance: &str) -> Option<Arc<Nap>> {
        self.naps().get(instance).cloned()
    }

    /// Takes the config's word on each instance it knows, and forgets the ones it no longer names.
    pub fn sync(&self, instances: &[InstanceSpec]) {
        self.naps()
            .retain(|id, _| instances.iter().any(|i| i.id == *id));
        for spec in instances {
            if let Some(nap) = self.nap(&spec.id) {
                nap.wish().after = wanted(spec);
            }
        }
    }

    /// Decides, before `spec` is started or adopted, whether it may sleep. One that already runs
    /// stays as it was started: changing that would stop it.
    pub async fn consider(&self, spec: &InstanceSpec) -> Option<Arc<Nap>> {
        if let Some(nap) = self.nap(&spec.id) {
            return Some(nap);
        }
        let started_so = self.runtime.may_sleep(&spec.id).await;
        if !started_so && !self.can_start(spec).await {
            return None;
        }
        let phase = match self.runtime.frozen(&spec.id).await {
            Some(frozen) => Phase::Asleep(frozen),
            None => Phase::Starting,
        };
        let wish = Wish {
            after: wanted(spec),
            not_before: Instant::now(),
        };
        let nap = Arc::new(Nap {
            id: spec.id.clone(),
            health_path: spec.health_path.clone(),
            listen: format!("{}:{}", self.bind, spec.port),
            address: self.runtime.sleeper_address(spec),
            phase: Arc::new(Mutex::new(phase)),
            wish: StdMutex::new(wish),
        });
        self.naps().insert(spec.id.clone(), Arc::clone(&nap));
        Some(nap)
    }

    async fn can_start(&self, spec: &InstanceSpec) -> bool {
        // Not known counts as running: the next pass asks again.
        if spec.sleep.is_none() || self.runtime.is_running(&spec.id).await.unwrap_or(true) {
            return false;
        }
        let why = if !self.runtime.can_freeze().await {
            "gVisor is not installed on this host"
        } else if let Err(e) = self.edge_up().await {
            note(&format!("{e}"));
            "the edge has no gates"
        } else {
            return true;
        };
        note(&format!("{} will not sleep: {why}", spec.id));
        false
    }

    /// The edge's gates, waiting a little for one that starts together with the agent.
    async fn edge_up(&self) -> Result<()> {
        let until = Instant::now() + EDGE_START;
        loop {
            match self.gates.list().await {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() >= until => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    /// The gates the edge serves: one per instance here.
    pub fn gates(&self) -> Vec<GateSpec> {
        self.naps()
            .values()
            .map(|n| GateSpec {
                listen: n.listen.clone(),
                instance: n.address.clone(),
            })
            .collect()
    }

    /// Whether the instance sleeps now; one being frozen or woken does not.
    pub fn asleep(&self, instance: &str) -> bool {
        let phase = self.nap(instance).and_then(|n| n.try_lock());
        phase.is_some_and(|p| matches!(*p, Phase::Asleep(_)))
    }

    /// The token this instance was started with, else a new one.
    pub fn token(&self, instance: &str) -> String {
        self.known_token(instance).unwrap_or_else(|| {
            let mut bytes = [0; 32];
            let random = ring::rand::SystemRandom::new();
            // Without randomness there is no token, and so no freeze route.
            if ring::rand::SecureRandom::fill(&random, &mut bytes).is_err() {
                return String::new();
            }
            base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, bytes)
        })
    }

    fn known_token(&self, instance: &str) -> Option<String> {
        let file = self.env_dir.join(format!("{instance}.env"));
        let env = parse_env_file(&std::fs::read_to_string(file).ok()?);
        env.into_iter()
            .find_map(|(k, v)| (k == FREEZE_TOKEN && !v.is_empty()).then_some(v))
    }

    /// Wakes whoever has a request waiting, or work due, and puts to sleep whoever is idle; forever.
    pub async fn run(self: Arc<Self>) {
        tokio::join!(Arc::clone(&self).serve_held(), self.tend());
    }

    async fn serve_held(self: Arc<Self>) {
        loop {
            let Ok(held) = self.gates.held(HELD_WAIT).await else {
                // The edge restarts, or is not up yet.
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            };
            for nap in self.all().into_iter().filter(|n| held.contains(&n.listen)) {
                let me = Arc::clone(&self);
                tokio::spawn(async move { me.wake(&nap, REQUEST).await });
            }
            if !held.is_empty() {
                // They stay listed until their gate opens.
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    async fn tend(self: Arc<Self>) {
        loop {
            tokio::time::sleep(TICK).await;
            let naps = self.all();
            if naps.is_empty() {
                continue;
            }
            let Ok(gates) = self.gates.list().await else {
                continue;
            };
            for nap in naps {
                let gate = gates.iter().find(|g| g.listen == nap.listen);
                // A freeze or a wake under way is left alone.
                if let Some(phase) = nap.try_lock() {
                    Arc::clone(&self).look(nap, phase, gate).await;
                }
            }
        }
    }

    /// Brings one instance and its gate where they should be.
    async fn look(
        self: Arc<Self>,
        nap: Arc<Nap>,
        phase: OwnedMutexGuard<Phase>,
        gate: Option<&GateState>,
    ) {
        let wish = *nap.wish();
        let open = gate.is_some_and(|g| g.open);
        let why = match &*phase {
            Phase::Asleep(_) if due(&phase) || wish.after.is_none() => "work due",
            Phase::Asleep(_) => {
                // An edge that started again may have opened it; a request may be in it already.
                if !open || matches!(self.gates.shut(&nap.listen, Duration::ZERO).await, Ok(true)) {
                    return;
                }
                REQUEST
            }
            Phase::Awake if open => {
                let (Some(after), Some(gate)) = (wish.after, gate) else {
                    return;
                };
                let idle = Duration::from_millis(gate.idle_ms) >= after && gate.inflight == 0;
                if idle && wish.not_before <= Instant::now() {
                    tokio::spawn(async move { self.doze(&nap, after, phase).await });
                }
                return;
            }
            Phase::Awake | Phase::Starting => "its start",
        };
        drop(phase);
        tokio::spawn(async move { self.wake(&nap, why).await });
    }

    /// Opens the gate once the instance answers, starting it first when it sleeps.
    async fn wake(&self, nap: &Nap, why: &str) {
        // Whoever holds the lock is already on it.
        let Some(mut phase) = nap.try_lock() else {
            return;
        };
        if matches!(*phase, Phase::Asleep(_)) {
            let began = Instant::now();
            *phase = self.revive(nap).await;
            if *phase == Phase::Awake {
                let took = began.elapsed().as_millis();
                note(&format!("woke {} in {took} ms ({why})", nap.id));
            }
            // The gate counts from the request on; other work has no such mark.
            if why != REQUEST {
                nap.wait(TRY_AGAIN);
            }
        } else if *phase == Phase::Starting && self.healthy(nap).await {
            *phase = Phase::Awake;
        }
        if *phase == Phase::Awake
            && let Err(e) = self.gates.open(&nap.listen).await
        {
            note(&format!("{}: {e}", nap.id));
        }
    }

    /// Restores the instance where it was, or starts it from nothing.
    async fn revive(&self, nap: &Nap) -> Phase {
        let restored = match self.runtime.restore(&nap.id).await {
            Ok(()) if self.answers_within(nap, RESTORED_WITHIN).await => return Phase::Awake,
            Ok(()) => "it does not answer".to_owned(),
            Err(e) => e.to_string(),
        };
        note(&format!(
            "{} could not be restored ({restored}): starting it again",
            nap.id
        ));
        self.start_again(nap).await
    }

    /// Ends whatever is left of the instance and starts it from nothing.
    async fn start_again(&self, nap: &Nap) -> Phase {
        if let Err(e) = self.runtime.restart(&nap.id).await {
            // The reconciler finds it stopped, and starts it.
            note(&format!("start {}: {e}", nap.id));
        }
        Phase::Starting
    }

    async fn answers_within(&self, nap: &Nap, time: Duration) -> bool {
        let until = Instant::now() + time;
        // Its liveness: the first request finds the rest as ready as it was.
        let url = format!("http://{}/health", nap.address);
        loop {
            let asked = self.http.get(&url).timeout(Duration::from_millis(500));
            if asked.send().await.is_ok() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Whether the instance answers its health path now.
    async fn healthy(&self, nap: &Nap) -> bool {
        let url = format!("http://{}{}", nap.address, nap.health_path);
        let asked = self.http.get(url).timeout(Duration::from_secs(2));
        asked.send().await.is_ok_and(|r| r.status().is_success())
    }

    /// Freezes an instance nobody used for `idle`. Whatever goes wrong, it ends awake.
    async fn doze(&self, nap: &Nap, idle: Duration, mut phase: OwnedMutexGuard<Phase>) {
        match self.gates.shut(&nap.listen, idle).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return note(&format!("{}: {e}", nap.id)),
        }
        match self.freeze(nap).await {
            Ok(Some(frozen)) => {
                let until = frozen.next_at.map_or_else(String::new, |at| {
                    format!(
                        " until {}",
                        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    )
                });
                note(&format!("{} sleeps{until}", nap.id));
                *phase = Phase::Asleep(frozen);
                return;
            }
            Ok(None) => {}
            Err(e) => {
                note(&format!("{} could not be frozen: {e}", nap.id));
                nap.wait(NOT_ABLE);
                if !self.runtime.is_running(&nap.id).await.unwrap_or(true) {
                    *phase = self.start_again(nap).await;
                    return;
                }
            }
        }
        // Not frozen after all: it works on, and so do its requests.
        let _ = self.ask(nap, "thaw").await;
        if let Err(e) = self.gates.open(&nap.listen).await {
            note(&format!("{}: {e}", nap.id));
        }
    }

    /// `None` when the app would rather not sleep now.
    async fn freeze(&self, nap: &Nap) -> Result<Option<Frozen>> {
        let answer = self.ask(nap, "freeze").await?;
        if answer.status() == StatusCode::CONFLICT {
            nap.wait(TRY_AGAIN);
            return Ok(None);
        }
        if !answer.status().is_success() {
            let status = answer.status();
            let why = format!("its /__blok/freeze answered {status}");
            return Err(AgentError::Runtime(why));
        }
        let prepared: Prepared = answer
            .json()
            .await
            .map_err(|e| AgentError::Runtime(format!("/__blok/freeze: {e}")))?;
        let next_at = [prepared.next_at, prepared.next_cron_at]
            .into_iter()
            .flatten()
            .min();
        if next_at.is_some_and(|at| at < Utc::now() + self.worth_it) {
            nap.wait(TRY_AGAIN);
            return Ok(None);
        }
        let frozen = Frozen { next_at };
        self.runtime.freeze(&nap.id, &frozen).await?;
        Ok(Some(frozen))
    }

    async fn ask(&self, nap: &Nap, what: &str) -> Result<reqwest::Response> {
        let token = self.known_token(&nap.id).unwrap_or_default();
        let url = format!("http://{}/__blok/{what}", nap.address);
        let sent = self.http.post(url).bearer_auth(token).send().await;
        sent.map_err(|e| AgentError::Runtime(format!("/__blok/{what}: {e}")))
    }
}

fn wanted(spec: &InstanceSpec) -> Option<Duration> {
    let sleep = spec
        .sleep
        .filter(|_| spec.state == InstanceTarget::Running)?;
    Some(Duration::from_secs(u64::from(sleep.after_secs)))
}

/// Whether the work it slept until is due.
fn due(phase: &Phase) -> bool {
    match phase {
        Phase::Asleep(Frozen { next_at: Some(at) }) => *at <= Utc::now() + EARLY,
        _ => false,
    }
}
