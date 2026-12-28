//! CLOUD-263: apps that sleep on a host of one's own. The agent's reconciler runs `blokctl serve`
//! as a process behind a real `blokctl edge`; an idle app is frozen (`SIGSTOP` here, gVisor under
//! Podman) and the edge holds the requests that come until it is back. No request may fail: while
//! apps fall asleep under traffic, when the frozen app is lost, when the edge or the agent restarts.
//! Run with `scripts/resilience/run.sh sleep`, and the last test (Podman, gVisor and systemd, as on
//! a real host) with `scripts/resilience/sleep-podman.sh`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_agent::control::{CertBundle, Control, GitAuth, LogLine};
use blok_agent::edge::FileEdge;
use blok_agent::history::HistoryPage;
use blok_agent::mesh::NoopMesh;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_agent::runtime::{PodmanRuntime, ProcessRuntime, Runtime};
use blok_agent::{AgentError, Result as AgentResult};
use blok_cloud_core::types::{
    EdgeConfig, HeartbeatReply, HostConfig, InstanceSpec, InstanceState, InstanceTarget, Inventory,
    Route, SleepSpec,
};
use resilience_common::{Db, Pg, SECRET, blokctl_bin, percentile};
use serde_json::{Value, json};
use tokio::sync::watch;

const APP: u16 = 3190;
const EDGE: (u16, u16) = (3191, 3192);
const HOST: &str = "shop.test";
const IMAGE: &str = "localhost/apps/blok-sleep:1";

/// The control plane of one host: the app's environment.
struct Env(BTreeMap<String, String>);

#[async_trait]
impl Control for Env {
    async fn heartbeat(&self, _: &Inventory) -> AgentResult<HeartbeatReply> {
        Ok(HeartbeatReply::default())
    }
    async fn instance_env(&self, _: &str) -> AgentResult<BTreeMap<String, String>> {
        Ok(self.0.clone())
    }
    async fn cert(&self, _: &str) -> AgentResult<CertBundle> {
        Err(AgentError::Invalid("no certificates here".into()))
    }
    async fn post_logs(&self, _: &str, _: &[LogLine]) -> AgentResult<()> {
        Ok(())
    }
    async fn post_history(&self, _: &str, _: &HistoryPage) -> AgentResult<()> {
        Ok(())
    }
    async fn git_auth(&self, _: &str) -> AgentResult<GitAuth> {
        Err(AgentError::Invalid("no builds here".into()))
    }
}

struct Host {
    dir: PathBuf,
    runtime: Arc<dyn Runtime>,
    env: Arc<Env>,
    edge: Child,
    config: watch::Sender<Option<HostConfig>>,
    agent: tokio::task::JoinHandle<()>,
    reconciler: Arc<Reconciler>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.edge.kill();
        let _ = self.edge.wait();
    }
}

fn start_edge(dir: &Path) -> Child {
    let log = std::fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("edge.log"))
        .unwrap();
    Command::new(blokctl_bin())
        .args(["edge", "--config"])
        .arg(dir.join("edge.json"))
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap()
}

fn config(after_secs: u32) -> HostConfig {
    HostConfig {
        version: 1,
        host_id: "hst_1".into(),
        generation: 1,
        instances: vec![InstanceSpec {
            id: "ins_shop".into(),
            app: "shop".into(),
            release: "rel_1".into(),
            image: IMAGE.into(),
            port: APP,
            cpu: 0.5,
            mem_mb: 256,
            health_path: "/ready".into(),
            state: InstanceTarget::Running,
            env_version: 1,
            sleep: Some(SleepSpec { after_secs }),
        }],
        edge: EdgeConfig {
            routes: vec![Route {
                host: HOST.into(),
                app: "shop".into(),
                upstreams: vec![format!("127.0.0.1:{APP}")],
                cert_id: None,
                redirect_http: false,
            }],
            ..EdgeConfig::default()
        },
        ..HostConfig::default()
    }
}

/// The agent of the host in `dir`, over a runtime that may already run its instances.
fn agent(
    dir: &Path,
    runtime: &Arc<dyn Runtime>,
    env: &Arc<Env>,
    config: watch::Receiver<Option<HostConfig>>,
) -> (Arc<Reconciler>, tokio::task::JoinHandle<()>) {
    let mut opts = ReconcilerOptions::new("127.0.0.1", dir.join("run"));
    opts.drain = Duration::ZERO;
    opts.worth_sleeping = Duration::from_secs(2);
    let edge = FileEdge::new(dir.join("edge.json"))
        .unwrap()
        .on_ports(EDGE.0, EDGE.1);
    let mesh = Arc::new(NoopMesh);
    let made = Reconciler::new(runtime.clone(), Arc::new(edge), mesh, env.clone(), opts);
    let reconciler = Arc::new(made.unwrap());
    let task = tokio::spawn(Arc::clone(&reconciler).run(config, Duration::from_millis(500)));
    (reconciler, task)
}

impl Host {
    async fn start(label: &str, pg: &Pg, after_secs: u32) -> Self {
        let dir = resilience_common::project(label, &[]).await;
        // Long enough to sleep through it.
        let timer = dir.join("workflows/v1/timer/timer.json");
        let text = std::fs::read_to_string(&timer).unwrap();
        std::fs::write(&timer, text.replace("\"3s\"", "\"9s\"")).unwrap();
        let blokctl = blokctl_bin();
        let exec = [
            blokctl.to_str().unwrap(),
            "--cwd",
            dir.to_str().unwrap(),
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "{port}",
            "--workers",
        ];
        let command = exec.iter().map(ToString::to_string).collect();
        let runtime = Arc::new(ProcessRuntime::new(command, &dir).unwrap());
        Self::start_on(dir, runtime, &pg.url, after_secs).await
    }

    /// The project in `dir`, run by `runtime`, with the database at `url`.
    async fn start_on(dir: PathBuf, runtime: Arc<dyn Runtime>, url: &str, after_secs: u32) -> Self {
        let env = Arc::new(Env(BTreeMap::from([
            ("DATABASE_URL".to_owned(), url.to_owned()),
            ("BLOK_JWT_SECRET".to_owned(), SECRET.to_owned()),
        ])));
        // The edge is up first, as on a host: it serves nothing yet.
        let empty = json!({ "listen": { "http": format!("0.0.0.0:{}", EDGE.1), "https": format!("0.0.0.0:{}", EDGE.0),
            "admin": format!("unix:{}", dir.join("edge.sock").display()) }, "routes": [] });
        std::fs::write(dir.join("edge.json"), empty.to_string()).unwrap();
        let edge = start_edge(&dir);
        let (config, rx) = watch::channel(Some(config(after_secs)));
        let (reconciler, agent) = agent(&dir, &runtime, &env, rx);
        let host = Self {
            dir,
            runtime,
            env,
            edge,
            config,
            agent,
            reconciler,
        };
        host.wait_state(InstanceState::Healthy, 60).await;
        host
    }

    fn restart_agent(&mut self) {
        self.agent.abort();
        let (reconciler, task) =
            agent(&self.dir, &self.runtime, &self.env, self.config.subscribe());
        (self.reconciler, self.agent) = (reconciler, task);
    }

    async fn state(&self) -> Option<InstanceState> {
        self.reconciler.statuses().await.first().map(|s| s.state)
    }

    async fn wait_state(&self, want: InstanceState, secs: u64) {
        let until = Instant::now() + Duration::from_secs(secs);
        while self.state().await != Some(want) {
            let last = self.reconciler.last_error().await;
            assert!(
                Instant::now() < until,
                "not {want:?}: {:?} {last:?}\n{}",
                self.state().await,
                std::fs::read_to_string(self.dir.join("edge.log")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The process of the app, from the kernel's list.
    fn app_pid() -> i32 {
        let out = Command::new("pgrep")
            .args([
                "-f",
                &format!("serve --host 127.0.0.1 --port {}", APP + 20_000),
            ])
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        text.lines().next().expect("the app runs").parse().unwrap()
    }
}

/// One request through the edge's public port: status, body and how long it took.
async fn ask(
    client: &reqwest::Client,
    method: reqwest::Method,
    path: &str,
    body: Value,
) -> (u16, String, f64) {
    let began = Instant::now();
    let url = format!("http://127.0.0.1:{}{path}", EDGE.1);
    let mut request = client.request(method.clone(), url).header("host", HOST);
    if method == reqwest::Method::POST {
        request = request.json(&body);
    }
    match request.send().await {
        Ok(answer) => {
            let status = answer.status().as_u16();
            let text = answer.text().await.unwrap_or_default();
            (status, text, began.elapsed().as_secs_f64() * 1000.0)
        }
        Err(e) => (0, e.to_string(), began.elapsed().as_secs_f64() * 1000.0),
    }
}

async fn flag(client: &reqwest::Client) -> (u16, String, f64) {
    ask(client, reqwest::Method::GET, "/flag", Value::Null).await
}

/// A crowd wakes a sleeping app: every request is answered, by the same process, in well under 1 s.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb and bun: scripts/resilience/run.sh sleep"]
async fn a_crowd_wakes_a_sleeping_app() {
    let pg = Pg::init("sleep");
    let host = Host::start("sleep", &pg, 1).await;
    let client = resilience_common::client();
    let pid = Host::app_pid();
    let mut took = Vec::new();
    for _ in 0..5 {
        host.wait_state(InstanceState::Asleep, 20).await;
        let crowd = futures::future::join_all((0..40).map(|_| flag(&client))).await;
        for (status, text, ms) in crowd {
            assert_eq!(status, 200, "{text}");
            took.push(ms);
        }
        host.wait_state(InstanceState::Healthy, 5).await;
    }
    assert_eq!(Host::app_pid(), pid, "restored, never started again");
    let (p50, p95) = (percentile(&took, 50.0), percentile(&took, 95.0));
    println!(
        "RESULT sleep_wake requests={} p50_ms={p50:.0} p95_ms={p95:.0}",
        took.len()
    );
    assert!(p95 < 1000.0);
}

/// Traffic with pauses about as long as the idle time: the app falls asleep between requests, and
/// some come exactly then. Every order answered is charged, once per step.
async fn race(host: &Host, db: &Db, secs: u64) {
    db.create_charges().await;
    let client = resilience_common::client();
    let (until, mut sent, mut slept) = (Instant::now() + Duration::from_secs(secs), 0_i64, 0);
    while Instant::now() < until {
        // 1.0 s to 2.4 s: before, at and after the second the agent looks.
        let pause = 1_000 + (sent * 137) % 1_400;
        tokio::time::sleep(Duration::from_millis(u64::try_from(pause).unwrap())).await;
        slept += i32::from(host.state().await == Some(InstanceState::Asleep));
        let order = json!({ "order": format!("race-{sent}"), "ms": 5, "hold": 0 });
        let (status, text, _) = ask(&client, reqwest::Method::POST, "/pay", order).await;
        assert_eq!(status, 200, "{text}");
        sent += 1;
    }
    let charged = db
        .count("SELECT count(*) AS n FROM res_charges", vec![])
        .await;
    println!("RESULT sleep_race sent={sent} found_asleep={slept} charges={charged}");
    assert!(slept > 0, "it never slept");
    assert_eq!(charged, sent * 2, "each order charged once per step");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb and bun: scripts/resilience/run.sh sleep"]
async fn no_request_is_lost_while_it_falls_asleep() {
    let pg = Pg::init("sleep-race");
    let host = Host::start("sleep-race", &pg, 1).await;
    race(&host, &Db::connect(&pg.url).await, 40).await;
}

/// The frozen app is lost (its process killed): the request that wakes it waits for a new one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb and bun: scripts/resilience/run.sh sleep"]
async fn a_failed_restore_starts_the_app_again() {
    let pg = Pg::init("sleep-lost");
    let host = Host::start("sleep-lost", &pg, 1).await;
    let client = resilience_common::client();
    host.wait_state(InstanceState::Asleep, 20).await;
    let pid = Host::app_pid();
    let killed = Command::new("kill").args(["-9", &pid.to_string()]).status();
    assert!(killed.unwrap().success());
    let (status, text, ms) = flag(&client).await;
    println!("RESULT sleep_cold status={status} ms={ms:.0}");
    assert_eq!(status, 200, "{text}");
    host.wait_state(InstanceState::Asleep, 20).await;
    assert_eq!(flag(&client).await.0, 200, "and it sleeps and wakes on");
}

/// Neither a new edge nor a new agent loses a sleeping app, or wakes it for nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb and bun: scripts/resilience/run.sh sleep"]
async fn the_edge_and_the_agent_restart_while_it_sleeps() {
    let pg = Pg::init("sleep-restart");
    let mut host = Host::start("sleep-restart", &pg, 1).await;
    let client = resilience_common::client();
    host.wait_state(InstanceState::Asleep, 20).await;
    let pid = Host::app_pid();
    host.restart_agent();
    host.wait_state(InstanceState::Asleep, 5).await;
    host.edge.kill().unwrap();
    host.edge.wait().unwrap();
    host.edge = start_edge(&host.dir);
    // Past the time a new edge gives the agent before it looks by itself.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(host.state().await, Some(InstanceState::Asleep));
    let (status, text, ms) = flag(&client).await;
    println!("RESULT sleep_restarts status={status} ms={ms:.0}");
    assert_eq!(status, 200, "{text}");
    assert_eq!(Host::app_pid(), pid);
}

/// A run waiting on a timer wakes its app by itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb and bun: scripts/resilience/run.sh sleep"]
async fn work_due_wakes_it_without_a_request() {
    let pg = Pg::init("sleep-timer");
    let host = Host::start("sleep-timer", &pg, 1).await;
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let client = resilience_common::client();
    let order = json!({ "order": "t1" });
    let (status, text, _) = ask(&client, reqwest::Method::POST, "/timer", order).await;
    assert!(status == 200 || status == 202, "{status} {text}");
    host.wait_state(InstanceState::Asleep, 6).await;
    let second = "SELECT count(*) AS n FROM res_charges WHERE step = 'second'";
    assert_eq!(db.count(second, vec![]).await, 0);
    assert_eq!(db.wait_for(second, &[], 1, 12).await, 1);
    println!("RESULT sleep_timer second=1");
}

/// The app's folder of the agent, where its frozen image is.
const FROZEN: &str = "/var/lib/blok-agent/frozen/ins_shop";

fn lines_of(program: &str, args: &[&str]) -> usize {
    let out = Command::new(program).args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().count()
}

/// Notices when the machine itself stops for a moment, as a CI runner sometimes does (BLOK-277): a
/// thread that does next to nothing, a 20 ms sleep and a few bytes put on the disk, over and over.
/// When even that takes [`Pulse::LATE`], a wake measured meanwhile says nothing about BLOK.
struct Pulse(Arc<Mutex<Beats>>);

struct Beats {
    /// When the beat under way began.
    began: Instant,
    /// When the last late beat ended.
    late: Option<Instant>,
}

impl Pulse {
    /// Far over a beat of a busy machine, far under the wakes this test refuses.
    const LATE: Duration = Duration::from_millis(400);

    fn start() -> Self {
        let beats = Arc::new(Mutex::new(Beats {
            began: Instant::now(),
            late: None,
        }));
        let kept = Arc::downgrade(&beats);
        let path = resilience_common::fresh_dir("pulse").join("beat");
        std::thread::spawn(move || {
            while let Some(beats) = kept.upgrade() {
                let began = Instant::now();
                beats.lock().unwrap().began = began;
                drop(beats);
                std::thread::sleep(Duration::from_millis(20));
                let mut file = std::fs::File::create(&path).unwrap();
                file.write_all(b"beat").unwrap();
                file.sync_all().unwrap();
                if began.elapsed() >= Self::LATE {
                    let Some(beats) = kept.upgrade() else { break };
                    beats.lock().unwrap().late = Some(Instant::now());
                }
            }
        });
        Self(beats)
    }

    /// Whether a beat was late at any moment since `from`, the one under way included.
    fn missed_since(&self, from: Instant) -> bool {
        let beats = self.0.lock().unwrap();
        beats.began.elapsed() >= Self::LATE || beats.late.is_some_and(|at| at >= from)
    }
}

#[test]
fn a_pause_of_the_machine_is_noticed() {
    let pulse = Pulse::start();
    let calm = || {
        let from = Instant::now();
        std::thread::sleep(Duration::from_millis(100));
        !pulse.missed_since(from)
    };
    // Once in twenty is enough: this machine may pause too.
    assert!((0..20).any(|_| calm()));
    let from = Instant::now();
    // Stopped whole, as every process of a paused machine is.
    let me = std::process::id();
    let pause = format!("kill -STOP {me}; sleep 1; kill -CONT {me}");
    let done = Command::new("sh").args(["-c", &pause]).status().unwrap();
    assert!(done.success());
    assert!(pulse.missed_since(from));
    assert!((0..20).any(|_| calm()));
}

/// The whole of it on a host: Quadlet units, gVisor, the app's own network and users, a read-only
/// root. The image is made by the script, which also runs the database at `BLOK_SLEEP_PG`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs root, systemd, podman and gVisor: scripts/resilience/sleep-podman.sh"]
async fn on_podman_and_gvisor() {
    let Ok(url) = std::env::var("BLOK_SLEEP_PG") else {
        println!("skipped: BLOK_SLEEP_PG is not set");
        return;
    };
    let dir = resilience_common::fresh_dir("sleep-podman");
    let host = Host::start_on(dir, Arc::new(PodmanRuntime::default()), &url, 1).await;
    let client = resilience_common::client();
    let pulse = Pulse::start();
    let (mut took, mut paused) = (Vec::new(), Vec::new());
    while took.len() < 30 {
        host.wait_state(InstanceState::Asleep, 20).await;
        let from = Instant::now();
        let (status, text, ms) = flag(&client).await;
        assert_eq!(status, 200, "{text}");
        if pulse.missed_since(from) {
            paused.push(ms);
            assert!(paused.len() <= 5, "the machine keeps pausing: {paused:.0?}");
        } else {
            took.push(ms);
        }
    }
    let (p50, p95) = (percentile(&took, 50.0), percentile(&took, 95.0));
    println!("RESULT sleep_podman wakes=30 p50_ms={p50:.0} p95_ms={p95:.0} paused_ms={paused:.0?}");
    // The app reaches this machine at its network's gateway.
    let local = url.replace("10.91.49.217", "127.0.0.1");
    race(&host, &Db::connect(&local).await, 60).await;

    // A damaged image: the app starts from nothing, and the request still waits for it.
    host.wait_state(InstanceState::Asleep, 20).await;
    let pages = std::fs::File::options()
        .write(true)
        .open(Path::new(FROZEN).join("image/pages.img"));
    pages.unwrap().set_len(4096).unwrap();
    let (status, text, ms) = flag(&client).await;
    println!("RESULT sleep_podman_damaged status={status} ms={ms:.0}");
    assert_eq!(status, 200, "{text}");

    // An image of another boot is not used.
    host.wait_state(InstanceState::Asleep, 20).await;
    std::fs::write(Path::new(FROZEN).join("image/boot"), "another\n").unwrap();
    let (status, text, ms) = flag(&client).await;
    println!("RESULT sleep_podman_reboot status={status} ms={ms:.0}");
    assert_eq!(status, 200, "{text}");

    assert_eq!(lines_of("podman", &["ps", "--all", "--quiet"]), 1);
    let links = lines_of("ip", &["-o", "link", "show", "type", "veth"]);
    assert_eq!(links, 1, "no network of an earlier container is left");
    let logs = host.runtime.logs("ins_shop", 50).await.unwrap();
    assert!(!logs.is_empty(), "its output outlives its containers");
    host.runtime.stop("ins_shop").await.unwrap();
    assert!(!Path::new(FROZEN).exists());
    assert!(p95 < 1000.0, "p95 {p95:.0} ms");
}
