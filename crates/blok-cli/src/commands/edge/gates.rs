//! The edge's gates (`"gates"` in `edge.json`, CLOUD-263): an address of its own in front of each
//! app instance that may sleep. The host's agent shuts and opens them through the admin socket and
//! is told at once when a request waits for a sleeping one.
//!
//! A gate starts shut, since a new edge cannot know which instances sleep. The agent opens those
//! that are up; when nobody says anything for [`UNTOLD`], one whose instance answers
//! opens by itself, so an edge that restarts while the agent is down keeps serving.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use blok_router::{Gate, GateStatus, Upstream};
use serde::Serialize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

/// How long a new gate waits for the agent before it looks at its instance.
const UNTOLD: Duration = Duration::from_secs(3);
const ANSWER_WITHIN: Duration = Duration::from_secs(1);

/// One gate of the file, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatePlan {
    /// Where the edges of every host send the instance's requests.
    pub listen: SocketAddr,
    /// Where the instance itself listens.
    pub instance: Upstream,
}

/// A gate as `GET /gates` answers it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateDoc {
    listen: String,
    open: bool,
    inflight: u64,
    held: usize,
    idle_ms: u64,
}

impl GateDoc {
    fn of(listen: SocketAddr, status: &GateStatus) -> Self {
        Self {
            listen: listen.to_string(),
            open: status.open,
            inflight: status.inflight,
            held: status.held,
            idle_ms: u64::try_from(status.idle.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

#[derive(Debug)]
struct Running {
    gate: Gate,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    /// The agent spoke of this gate: it alone opens it.
    told: Arc<std::sync::atomic::AtomicBool>,
}

/// The gates of one edge, by the address they listen on.
#[derive(Debug, Default)]
pub struct Gates {
    running: Mutex<BTreeMap<SocketAddr, Running>>,
    /// Gates that left the file and still finish their requests.
    leaving: Mutex<Vec<JoinHandle<()>>>,
    waiting: Arc<Notify>,
}

impl Gates {
    fn running(&self) -> std::sync::MutexGuard<'_, BTreeMap<SocketAddr, Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn leave(&self, gate: Running) {
        let _ = gate.stop.send(true);
        let mut leaving = self.leaving.lock().unwrap_or_else(PoisonError::into_inner);
        leaving.retain(|task| !task.is_finished());
        leaving.push(gate.task);
    }

    /// Serves exactly `plans`: a gate that stays is not touched, one that left drains. Answers why
    /// some cannot listen yet (the host's mesh address may come up later); the next call tries them
    /// again.
    pub fn apply(&self, plans: &[GatePlan], drain: Duration) -> Vec<String> {
        let mut running = self.running();
        let gone: Vec<SocketAddr> = running
            .iter()
            .filter(|(at, r)| {
                let same = |p: &GatePlan| p.listen == **at && p.instance == *r.gate.instance();
                !plans.iter().any(same)
            })
            .map(|(at, _)| *at)
            .collect();
        for gate in gone.iter().filter_map(|at| running.remove(at)) {
            self.leave(gate);
        }
        let mut problems = Vec::new();
        for plan in plans {
            if running.contains_key(&plan.listen) {
                continue;
            }
            match self.start(plan, drain) {
                Ok(gate) => {
                    running.insert(plan.listen, gate);
                }
                Err(e) => problems.push(format!("cannot listen on {} (gate): {e}", plan.listen)),
            }
        }
        problems
    }

    fn start(&self, plan: &GatePlan, drain: Duration) -> std::io::Result<Running> {
        let listener = blok_router::bind_reuseport(plan.listen)?;
        let gate = Gate::new(plan.instance.clone(), Arc::clone(&self.waiting));
        let (stop, mut stopping) = watch::channel(false);
        let stopped = async move {
            let _ = stopping.wait_for(|stop| *stop).await;
        };
        let task = tokio::spawn(blok_router::serve_gate(
            listener,
            gate.clone(),
            stopped,
            drain,
        ));
        let told = Arc::default();
        tokio::spawn(open_untold(gate.clone(), Arc::clone(&told)));
        Ok(Running {
            gate,
            stop,
            task,
            told,
        })
    }

    /// The gate on `listen`, which the agent speaks for from now on.
    fn told(&self, listen: SocketAddr) -> Option<Gate> {
        let running = self.running();
        let r = running.get(&listen)?;
        r.told.store(true, std::sync::atomic::Ordering::SeqCst);
        Some(r.gate.clone())
    }

    /// Opens the gate on `listen`; `false` when there is none.
    pub fn open(&self, listen: SocketAddr) -> bool {
        self.told(listen).map(|gate| gate.open()).is_some()
    }

    /// Shuts the gate on `listen` when it was idle for `idle`: `Some(Err(..))` says what it is
    /// doing instead, `None` that there is none.
    pub fn shut(&self, listen: SocketAddr, idle: Duration) -> Option<Result<(), GateDoc>> {
        let gate = self.told(listen)?;
        Some(gate.shut(idle).map_err(|s| GateDoc::of(listen, &s)))
    }

    /// Every gate and what it is doing.
    pub fn list(&self) -> Vec<GateDoc> {
        self.running()
            .iter()
            .map(|(at, r)| GateDoc::of(*at, &r.gate.status()))
            .collect()
    }

    fn held_now(&self) -> Vec<String> {
        self.running()
            .iter()
            .filter(|(_, r)| r.gate.held())
            .map(|(at, _)| at.to_string())
            .collect()
    }

    /// The gates where requests wait, as soon as there is one, or none after `wait`.
    pub async fn held(&self, wait: Duration) -> Vec<String> {
        let until = tokio::time::Instant::now() + wait;
        loop {
            // Registered before the gates are read, so a request in between is not missed.
            let waiting = self.waiting.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            let held = self.held_now();
            if !held.is_empty() || tokio::time::timeout_at(until, waiting).await.is_err() {
                return held;
            }
        }
    }

    /// Stops accepting and waits for the requests in flight, up to each gate's drain.
    pub async fn stop(&self) {
        let running = std::mem::take(&mut *self.running());
        for gate in running.into_values() {
            self.leave(gate);
        }
        let leaving =
            std::mem::take(&mut *self.leaving.lock().unwrap_or_else(PoisonError::into_inner));
        for task in leaving {
            let _ = task.await;
        }
    }
}

async fn open_untold(gate: Gate, told: Arc<std::sync::atomic::AtomicBool>) {
    tokio::time::sleep(UNTOLD).await;
    if told.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if answers(&gate).await && !told.load(std::sync::atomic::Ordering::SeqCst) {
        gate.open();
    }
}

/// Whether the instance answers a request. A connection alone says little: the kernel takes one for
/// a process that is stopped.
async fn answers(gate: &Gate) -> bool {
    let address = gate.instance().authority().to_string();
    let ask = async {
        let mut conn = TcpStream::connect(&address).await?;
        let request =
            format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        conn.write_all(request.as_bytes()).await?;
        conn.read(&mut [0; 16]).await
    };
    let answer = tokio::time::timeout(ANSWER_WITHIN, ask).await;
    matches!(answer, Ok(Ok(read)) if read > 0)
}
