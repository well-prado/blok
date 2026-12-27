//! The edge's gates (`"gates"` in `edge.json`, CLOUD-263): an address of its own in front of each
//! app instance that may sleep. The host's agent shuts and opens them through the admin socket and
//! is told at once when a request waits for a sleeping one.
//!
//! A gate starts shut, since a new edge cannot know which instances sleep. The agent opens those
//! that are up; when nobody says anything for [`UNTOLD`], one whose instance answers
//! opens by itself, so an edge that restarts while the agent is down keeps serving.
//!
//! An edge that stops no longer hears the agent: the next one took the admin socket. A request it
//! still holds is passed on when the next edge's gate on the same address lets one through.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use blok_router::{Gate, GateStatus, HOLD_FOR, Upstream};
use serde::Serialize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, JoinSet};

/// How long a new gate waits for the agent before it looks at its instance.
const UNTOLD: Duration = Duration::from_secs(3);
const ANSWER_WITHIN: Duration = Duration::from_secs(1);
/// How often a stopping edge looks at a gate that may hold a request.
const LOOK_EVERY: Duration = Duration::from_millis(100);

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

    /// Stops accepting and waits for the requests in flight, up to each gate's drain. Those still
    /// held wake their instance through the edge that took over (see [`follow_next`]).
    pub async fn stop(&self) {
        let running = std::mem::take(&mut *self.running());
        // Dropped with this call, once every gate has drained.
        let mut following = JoinSet::new();
        for (listen, gate) in running {
            following.spawn(follow_next(gate.gate.clone(), listen));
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

/// Opens a stopping edge's `gate` once the next edge's gate on the same address, `listen`, passed a
/// request: the agent sees that request wait there and wakes the instance. The instance answering
/// by itself is not enough, since it still does while the agent is freezing it.
async fn follow_next(gate: Gate, listen: SocketAddr) {
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        if gate.held() && healthy(&listen.to_string(), HOLD_FOR).await && answers(&gate).await {
            gate.open();
            return;
        }
    }
}

/// Whether the instance answers a request. A connection alone says little: the kernel takes one for
/// a process that is stopped.
async fn answers(gate: &Gate) -> bool {
    let answer = first_bytes(gate.instance().authority().as_str(), ANSWER_WITHIN).await;
    answer.is_some()
}

/// Whether `GET /health` on `address` answers 200 `within` that time.
async fn healthy(address: &str, within: Duration) -> bool {
    let answer = first_bytes(address, within).await;
    answer.is_some_and(|line| line.starts_with(b"HTTP/1.1 200"))
}

/// The start of what `GET /health` on `address` answers.
async fn first_bytes(address: &str, within: Duration) -> Option<Vec<u8>> {
    let ask = async {
        let mut conn = TcpStream::connect(address).await?;
        let request =
            format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        conn.write_all(request.as_bytes()).await?;
        let mut start = Vec::new();
        conn.take(16).read_to_end(&mut start).await?;
        std::io::Result::Ok(start)
    };
    let answer = tokio::time::timeout(within, ask).await.ok()?.ok()?;
    (!answer.is_empty()).then_some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Failure = Box<dyn std::error::Error + Send + Sync>;
    const DRAIN: Duration = Duration::from_secs(5);

    fn free() -> std::io::Result<SocketAddr> {
        std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()
    }

    fn plan(instance: SocketAddr) -> Result<GatePlan, Failure> {
        Ok(GatePlan {
            listen: free()?,
            instance: Upstream::parse(&instance.to_string())?,
        })
    }

    /// An instance that answers every request with 200.
    async fn instance_up(at: SocketAddr) -> Result<JoinHandle<()>, Failure> {
        let listener = tokio::net::TcpListener::bind(at).await?;
        Ok(tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let _ = conn.read(&mut [0; 1024]).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nup";
                let _ = conn.write_all(answer).await;
            }
        }))
    }

    /// An edge on `plan` with one request waiting at its shut gate.
    async fn holding(plan: &GatePlan) -> Result<(Gates, JoinHandle<bool>), Failure> {
        let gates = Gates::default();
        assert_eq!(
            gates.apply(std::slice::from_ref(plan), DRAIN),
            Vec::<String>::new()
        );
        let listen = plan.listen.to_string();
        let asked = tokio::spawn(async move { healthy(&listen, DRAIN * 2).await });
        assert_eq!(gates.held(DRAIN).await, [plan.listen.to_string()]);
        Ok((gates, asked))
    }

    #[tokio::test]
    async fn a_request_held_by_a_stopping_edge_passes_when_the_next_one_wakes_the_app()
    -> Result<(), Failure> {
        let instance = free()?;
        let plan = plan(instance)?;
        let (old, asked) = holding(&plan).await?;
        let next = Gates::default();
        assert_eq!(
            next.apply(std::slice::from_ref(&plan), DRAIN),
            Vec::<String>::new()
        );
        let agent = async {
            let held = next.held(DRAIN).await;
            assert_eq!(held, [plan.listen.to_string()], "the agent is told");
            let up = instance_up(instance).await?;
            assert!(next.open(plan.listen));
            Ok::<_, Failure>(up)
        };
        let ((), up) = tokio::join!(old.stop(), agent);
        assert!(asked.await?, "the held request was answered");
        up?.abort();
        Ok(())
    }

    #[tokio::test]
    async fn an_instance_that_answers_while_its_gate_is_shut_gets_nothing() -> Result<(), Failure> {
        let instance = free()?;
        let plan = plan(instance)?;
        let up = instance_up(instance).await?;
        let gates = Gates::default();
        assert_eq!(
            gates.apply(std::slice::from_ref(&plan), DRAIN),
            Vec::<String>::new()
        );
        let gate = gates.told(plan.listen).ok_or("no gate")?;
        let asked = tokio::spawn({
            let gate = gate.clone();
            let nobody = free()?;
            async move { follow_next(gate, nobody).await }
        });
        let listen = plan.listen.to_string();
        let held = tokio::spawn(async move { healthy(&listen, DRAIN).await });
        gates.held(DRAIN).await;
        tokio::time::sleep(LOOK_EVERY * 5).await;
        assert!(
            !gate.status().open,
            "no edge took over: the gate stays shut"
        );
        asked.abort();
        held.abort();
        up.abort();
        Ok(())
    }
}
