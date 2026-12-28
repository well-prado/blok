//! Fakes shared by the agent's tests: a runtime whose instances are in-process HTTP servers, a
//! control plane in memory and an edge that records what it was given.
#![allow(
    dead_code,
    clippy::missing_panics_doc,
    clippy::unwrap_used,
    clippy::expect_used
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use blok_agent::control::{CertBundle, Control, GitAuth, LogLine};
use blok_agent::edge::{Edge, GateSpec, HostTraffic, UpstreamLoad};
use blok_agent::history::HistoryPage;
use blok_agent::render::EdgeCert;
use blok_agent::runtime::{ImageStream, Runtime, Stats};
use blok_agent::saved::Seal;
use blok_agent::{AgentError, Result};
use blok_cloud_core::types::{
    EdgeConfig, HeartbeatReply, HostConfig, InstanceSpec, InstanceTarget, Inventory, Route,
};

/// A port nobody listens on now, below the ones the kernel gives outgoing connections: a test's own
/// client could take one of those before its server listens on it.
pub fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    let seed = u16::try_from(std::process::id() % 1_000).expect("below 1000") * 10;
    (0..10_000)
        .map(|_| NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        .map(|n| 20_000 + (seed + n) % 10_000)
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("free port")
}

pub fn spec(id: &str, release: &str, port: u16, state: InstanceTarget) -> InstanceSpec {
    InstanceSpec {
        id: id.into(),
        app: "app_shop".into(),
        release: release.into(),
        image: format!("apps/shop:{release}"),
        port,
        cpu: 0.5,
        mem_mb: 256,
        health_path: "/ready".into(),
        state,
        env_version: 1,
        sleep: None,
    }
}

pub fn config(generation: u64, instances: Vec<InstanceSpec>, upstreams: &[u16]) -> HostConfig {
    HostConfig {
        version: 1,
        host_id: "hst_1".into(),
        generation,
        instances,
        edge: EdgeConfig {
            routes: vec![Route {
                host: "shop.test".into(),
                app: "app_shop".into(),
                upstreams: upstreams.iter().map(|p| format!("127.0.0.1:{p}")).collect(),
                cert_id: None,
                redirect_http: false,
            }],
            ..EdgeConfig::default()
        },
        ..HostConfig::default()
    }
}

#[derive(Debug)]
pub struct FakeInstance {
    pub spec: InstanceSpec,
    pub env_file: Option<String>,
    pub server: Option<tokio::task::JoinHandle<()>>,
}

/// Instances are axum servers answering 200 on every path, unless the port is in `refuse`.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    pub instances: Mutex<HashMap<String, FakeInstance>>,
    pub events: Mutex<Vec<(Instant, String)>>,
    pub refuse: Mutex<Vec<u16>>,
    /// The digests `save_image` has.
    pub images: Mutex<Vec<String>>,
}

impl FakeRuntime {
    pub fn events(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(_, e)| e.clone())
            .collect()
    }
    pub fn event_time(&self, event: &str) -> Option<Instant> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .find(|(_, e)| e == event)
            .map(|(t, _)| *t)
    }
    /// The instance's server dies (a crash).
    pub fn crash(&self, id: &str) {
        if let Some(i) = self.instances.lock().unwrap().get_mut(id)
            && let Some(s) = i.server.take()
        {
            s.abort();
        }
    }
    fn record(&self, e: String) {
        self.events.lock().unwrap().push((Instant::now(), e));
    }
}

async fn serve_ok(port: u16) -> Option<tokio::task::JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .ok()?;
    let app = axum::Router::new().fallback(|| async { "ok" });
    Some(tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    }))
}

#[async_trait]
impl Runtime for FakeRuntime {
    async fn start(&self, spec: &InstanceSpec, _bind: &str, env_file: Option<&Path>) -> Result<()> {
        self.crash(&spec.id);
        let server = if self.refuse.lock().unwrap().contains(&spec.port) {
            None
        } else {
            serve_ok(spec.port).await
        };
        let env_file = env_file.map(|p| std::fs::read_to_string(p).unwrap_or_default());
        self.record(format!("start {} {}", spec.id, spec.release));
        let inst = FakeInstance {
            spec: spec.clone(),
            env_file,
            server,
        };
        self.instances.lock().unwrap().insert(spec.id.clone(), inst);
        Ok(())
    }
    async fn stop(&self, id: &str) -> Result<()> {
        self.crash(id);
        if self.instances.lock().unwrap().remove(id).is_some() {
            self.record(format!("stop {id}"));
        }
        Ok(())
    }
    async fn list(&self) -> Result<Vec<String>> {
        Ok(self.instances.lock().unwrap().keys().cloned().collect())
    }
    async fn is_running(&self, id: &str) -> Result<bool> {
        Ok(self.instances.lock().unwrap().get(id).is_some_and(|i| {
            i.server.as_ref().is_some_and(|s| !s.is_finished())
                || self.refuse.lock().unwrap().contains(&i.spec.port)
        }))
    }
    async fn stats(&self) -> HashMap<String, Stats> {
        HashMap::new()
    }
    async fn logs(&self, id: &str, tail: u32) -> Result<Vec<LogLine>> {
        Ok((0..tail.min(2))
            .map(|n| LogLine {
                at: "2026-12-21T14:00:00Z".into(),
                stream: "stdout".into(),
                text: format!("{id} line {n}"),
            })
            .collect())
    }
    async fn build(&self, _dir: &Path, _image: &str) -> Result<String> {
        Ok(format!("sha256:{}", "a".repeat(64)))
    }
    async fn remove_images(&self, keep: &BTreeSet<String>) -> Result<()> {
        self.record(format!(
            "keep {}",
            keep.iter().cloned().collect::<Vec<_>>().join(" ")
        ));
        Ok(())
    }
    async fn save_image(&self, digest: &str) -> Result<ImageStream> {
        if self.images.lock().unwrap().iter().any(|i| i == digest) {
            let archive = format!("archive of {digest}").into_bytes();
            return Ok(Box::new(std::io::Cursor::new(archive)));
        }
        Err(AgentError::Runtime("fake".into()))
    }
}

/// A control plane in memory: env per instance, certs, logs received.
#[derive(Debug, Default)]
pub struct FakeControl {
    pub env: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    pub env_fetches: Mutex<Vec<String>>,
    pub logs: Mutex<Vec<(String, Vec<LogLine>)>>,
    pub pages: Mutex<Vec<(String, HistoryPage)>>,
    /// Why env and certificate requests fail now.
    pub failing: Mutex<Option<fn() -> AgentError>>,
    /// The certificate given with every repository's access.
    pub git_ca: Option<String>,
}

impl FakeControl {
    fn check(&self) -> Result<()> {
        self.failing.lock().unwrap().map_or(Ok(()), |e| Err(e()))
    }
}

/// Sealed text is the name and the text, reversed: not readable, and bound to its name.
#[derive(Debug)]
pub struct FakeSeal;

#[async_trait]
impl Seal for FakeSeal {
    async fn seal(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let whole = [name.as_bytes(), b"|", plain].concat();
        Ok(whole.into_iter().rev().collect())
    }
    async fn open(&self, name: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let whole: Vec<u8> = sealed.iter().rev().copied().collect();
        let prefix = format!("{name}|");
        whole
            .strip_prefix(prefix.as_bytes())
            .map(<[u8]>::to_vec)
            .ok_or_else(|| AgentError::Runtime("sealed under another name".into()))
    }
}

#[async_trait]
impl Control for FakeControl {
    async fn heartbeat(&self, _inventory: &Inventory) -> Result<HeartbeatReply> {
        Ok(HeartbeatReply::default())
    }
    async fn instance_env(&self, id: &str) -> Result<BTreeMap<String, String>> {
        self.env_fetches.lock().unwrap().push(id.to_owned());
        self.check()?;
        Ok(self
            .env
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default())
    }
    async fn cert(&self, id: &str) -> Result<CertBundle> {
        self.check()?;
        Ok(CertBundle {
            chain_pem: format!("chain-{id}"),
            key_pem: format!("key-{id}"),
            version: 1,
        })
    }
    async fn git_auth(&self, _build: &str) -> Result<GitAuth> {
        Ok(GitAuth {
            header: "Authorization: Basic Zm9yLXRlc3Rz".into(),
            ca: self.git_ca.clone(),
        })
    }
    async fn post_history(&self, id: &str, page: &HistoryPage) -> Result<()> {
        let mut pages = self.pages.lock().unwrap();
        pages.push((id.to_owned(), page.clone()));
        Ok(())
    }
    async fn post_logs(&self, id: &str, lines: &[LogLine]) -> Result<()> {
        self.logs
            .lock()
            .unwrap()
            .push((id.to_owned(), lines.to_vec()));
        Ok(())
    }
}

/// Records every edge config applied.
#[derive(Debug, Default)]
pub struct RecordingEdge {
    pub applied: Mutex<Vec<(Instant, EdgeConfig, Vec<EdgeCert>)>>,
    /// Set when the edge restarted and lost its config, until the next `apply`.
    pub restarted: std::sync::atomic::AtomicBool,
    pub traffic: Mutex<Option<Vec<HostTraffic>>>,
}

impl RecordingEdge {
    pub fn last_upstreams(&self) -> Vec<String> {
        self.applied
            .lock()
            .unwrap()
            .last()
            .map(|(_, e, _)| e.routes[0].upstreams.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Edge for RecordingEdge {
    async fn holds_config(&self) -> bool {
        !self.restarted.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn apply(
        &self,
        edge: &EdgeConfig,
        certs: &[EdgeCert],
        _gates: &[GateSpec],
    ) -> Result<()> {
        self.restarted
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.applied
            .lock()
            .unwrap()
            .push((Instant::now(), edge.clone(), certs.to_vec()));
        Ok(())
    }
    async fn host_traffic(&self) -> Option<Vec<HostTraffic>> {
        self.traffic.lock().unwrap().clone()
    }
    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad> {
        HashMap::new()
    }
}

pub type Fakes = (Arc<FakeRuntime>, Arc<RecordingEdge>, Arc<FakeControl>);

pub fn fakes() -> Fakes {
    (Arc::default(), Arc::default(), Arc::default())
}
