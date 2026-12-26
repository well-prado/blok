//! The edge in front of the instances. [`CaddyEdge`] loads a whole config through Caddy's admin API;
//! [`FileEdge`] writes `edge.json` for `blokctl edge` (CLOUD-46), waits until the edge serves it, and
//! reads the requests per second it counts (CLOUD-209).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_cloud_core::types::EdgeConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::fsutil::{Owner, shared_dir, write_owned};
use blok_cloud_core::render::{CADDY_ADMIN_ORIGIN, CADDY_CONFIG_ID, caddy_json};

use crate::render::{EdgeCert, render_err};
use crate::{AgentError, Result};

/// Load on one upstream (`host:port`), as the edge sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UpstreamLoad {
    pub inflight: f64,
    pub rps: f64,
}

/// What the edge answered for one host since it started.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTraffic {
    pub host: String,
    pub requests: u64,
    pub errors: u64,
    pub time_ms: u64,
}

/// An address of the edge's own in front of an instance that may sleep: requests for `listen` go to
/// `instance` while the gate is open and wait at it while it is shut.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GateSpec {
    pub listen: String,
    pub instance: String,
}

/// What a gate is doing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateState {
    pub listen: String,
    pub open: bool,
    pub inflight: u64,
    /// Requests waiting for the instance.
    pub held: usize,
    /// Since the last request.
    pub idle_ms: u64,
}

/// The gates of an edge that has them ([`GateSpec`]).
#[async_trait]
pub trait Gates: Send + Sync {
    async fn list(&self) -> Result<Vec<GateState>>;
    /// The gates (`listen`) where requests wait, as soon as there is one, or none after `wait`.
    async fn held(&self, wait: Duration) -> Result<Vec<String>>;
    async fn open(&self, listen: &str) -> Result<()>;
    /// Holds requests from now on; `false` when the gate was not idle for `idle`.
    async fn shut(&self, listen: &str, idle: Duration) -> Result<bool>;
}

/// What the reconciler asks of the edge.
#[async_trait]
pub trait Edge: Send + Sync {
    /// Serves `edge` with `certs` from now on, without dropping requests in flight.
    async fn apply(&self, edge: &EdgeConfig, certs: &[EdgeCert], gates: &[GateSpec]) -> Result<()>;
    /// The gates it can hold requests at; `None`: no instance behind it can sleep.
    fn gates(&self) -> Option<std::sync::Arc<dyn Gates>> {
        None
    }
    /// Requests in flight (and per second, when the edge counts them) per upstream.
    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad>;
    /// What each host was answered since the edge started; `None` when it does not say.
    async fn host_traffic(&self) -> Option<Vec<HostTraffic>> {
        None
    }
    /// Whether the edge still serves what [`Self::apply`] gave it. `false` (it restarted and came
    /// back empty) makes the reconciler apply it again.
    async fn holds_config(&self) -> bool {
        true
    }
    /// What the edge took but cannot serve, reported while it lasts.
    fn problems(&self) -> Vec<String> {
        Vec::new()
    }
}

/// The edge of a host that serves no app: a sandbox host has none installed (CLOUD-383).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEdge;

#[async_trait]
impl Edge for NoEdge {
    /// Refuses routes, so an app sent here by mistake is an error and not a silence.
    async fn apply(&self, edge: &EdgeConfig, _: &[EdgeCert], _: &[GateSpec]) -> Result<()> {
        if edge.routes.is_empty() {
            return Ok(());
        }
        let why = "this host runs sandboxes only and has no edge for its routes";
        Err(AgentError::Edge(why.to_owned()))
    }

    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad> {
        HashMap::new()
    }
}

/// Caddy through its admin API, on a Unix socket (`unix//var/lib/caddy/admin.sock`) or a TCP
/// address (`http://127.0.0.1:2019`: only where no app shares the host's network).
#[derive(Debug, Clone)]
pub struct CaddyEdge {
    /// The admin address as Caddy writes it, kept in every config loaded.
    listen: String,
    /// The URL requests go to.
    admin: String,
    http: reqwest::Client,
}

impl CaddyEdge {
    pub fn new(admin: &str) -> Result<Self> {
        let admin = admin.trim_end_matches('/');
        let builder = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10));
        let (builder, listen, url) = match admin.strip_prefix("unix/") {
            Some(path) => (
                builder.unix_socket(PathBuf::from(path)),
                admin.to_owned(),
                format!("http://{CADDY_ADMIN_ORIGIN}"),
            ),
            None => (
                builder,
                admin.trim_start_matches("http://").to_owned(),
                admin.to_owned(),
            ),
        };
        let http = builder
            .build()
            .map_err(|e| AgentError::Edge(e.to_string()))?;
        Ok(Self {
            listen,
            admin: url,
            http,
        })
    }
}

#[derive(Debug, Deserialize)]
struct CaddyUpstream {
    address: String,
    #[serde(default)]
    num_requests: f64,
}

#[async_trait]
impl Edge for CaddyEdge {
    async fn apply(
        &self,
        edge: &EdgeConfig,
        certs: &[EdgeCert],
        _gates: &[GateSpec],
    ) -> Result<()> {
        let pems = certs
            .iter()
            .map(|c| {
                let chain = std::fs::read_to_string(&c.chain_file)?;
                let key = std::fs::read_to_string(&c.key_file)?;
                Ok((c.id.clone(), (chain, key)))
            })
            .collect::<Result<_>>()?;
        let body = caddy_json(edge, &pems, &self.listen).map_err(render_err)?;
        let resp = self
            .http
            .post(format!("{}/load", self.admin))
            .json(&body)
            .send()
            .await
            .map_err(|e| AgentError::Edge(format!("caddy /load: {e}")))?;
        if resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        Err(AgentError::Edge(format!(
            "caddy /load answered {status}: {text}"
        )))
    }

    /// Caddy's `/reverse_proxy/upstreams` counts requests in flight; it keeps no rate, so `rps` is 0.
    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad> {
        let Ok(resp) = self
            .http
            .get(format!("{}/reverse_proxy/upstreams", self.admin))
            .send()
            .await
        else {
            return HashMap::new();
        };
        let list: Vec<CaddyUpstream> = resp.json().await.unwrap_or_default();
        list.into_iter()
            .map(|u| {
                let load = UpstreamLoad {
                    inflight: u.num_requests,
                    rps: 0.0,
                };
                (u.address, load)
            })
            .collect()
    }

    async fn holds_config(&self) -> bool {
        self.http
            .get(format!("{}/id/{CADDY_CONFIG_ID}", self.admin))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
}

/// `blokctl edge` through its `edge.json`: written atomically, then read by the edge at once
/// (`POST /reload` on its admin socket), which also counts the requests of each upstream.
#[derive(Debug)]
pub struct FileEdge {
    path: PathBuf,
    /// The admin socket, written in the file and asked for the load.
    socket: PathBuf,
    /// The user the edge runs as, when it is not this one: the files are its.
    owner: Option<Owner>,
    /// Its https and http ports.
    ports: (u16, u16),
    http: reqwest::Client,
    rate: Mutex<Rate>,
    /// The certificates the edge left out of the last config it took.
    skipped: Mutex<Vec<String>>,
}

/// How long a config waits for an edge that is starting, before the pass goes on without it.
const EDGE_START: Duration = Duration::from_secs(3);

impl FileEdge {
    /// What its admin socket counts; `None` while it does not answer.
    async fn load(&self) -> Option<EdgeLoad> {
        let asked = self.http.get("http://localhost/load").send().await;
        let resp = asked.and_then(reqwest::Response::error_for_status).ok()?;
        resp.json().await.ok()
    }

    /// An edge that reads `path`, with its admin socket beside it (`edge.json` → `edge.sock`).
    pub fn new(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let socket = path.with_extension("sock");
        Self::with(path, socket, None)
    }

    /// An edge that reads `path`, listens on `socket` and runs as `owner`.
    pub fn with(path: PathBuf, socket: PathBuf, owner: Option<Owner>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .unix_socket(socket.clone())
            .build()
            .map_err(|e| AgentError::Edge(e.to_string()))?;
        Ok(Self {
            path,
            socket,
            owner,
            ports: (443, 80),
            http,
            rate: Mutex::default(),
            skipped: Mutex::default(),
        })
    }

    /// Has the edge listen on these ports instead of 443 and 80.
    #[must_use]
    pub fn on_ports(mut self, https: u16, http: u16) -> Self {
        self.ports = (https, http);
        self
    }

    fn cert_dir(&self) -> PathBuf {
        self.path.with_file_name("edge-certs")
    }

    /// Copies each certificate under a name its content gives it, so a renewal never changes a file
    /// the edge may be reading: chain and key always match.
    fn place_certs(&self, certs: &[EdgeCert]) -> Result<Vec<EdgeCert>> {
        let dir = self.cert_dir();
        shared_dir(&dir, self.owner)?;
        let place = |cert: &EdgeCert| {
            let (chain, key) = (
                std::fs::read(&cert.chain_file)?,
                std::fs::read(&cert.key_file)?,
            );
            let sum = Sha256::new_with_prefix(&chain)
                .chain_update(&key)
                .finalize();
            let sum = sum.first_chunk::<8>().map_or(0, |b| u64::from_be_bytes(*b));
            let at = |kind: &str| dir.join(format!("{}-{sum:016x}.{kind}.pem", cert.id));
            let (chain_file, key_file) = (at("crt"), at("key"));
            write_owned(&chain_file, &chain, 0o600, self.owner)?;
            write_owned(&key_file, &key, 0o600, self.owner)?;
            Ok(EdgeCert {
                chain_file,
                key_file,
                ..cert.clone()
            })
        };
        certs.iter().map(place).collect()
    }

    /// Removes the copies no certificate of `kept` uses.
    fn sweep_certs(&self, kept: &[EdgeCert]) -> Result<()> {
        for entry in std::fs::read_dir(self.cert_dir())? {
            let file = entry?.path();
            if !kept
                .iter()
                .any(|c| file == c.chain_file || file == c.key_file)
            {
                std::fs::remove_file(file)?;
            }
        }
        Ok(())
    }

    /// Has the edge read its file now; the certificates it left out, or why it refused the file.
    async fn reload(&self) -> Result<Vec<String>> {
        let started = Instant::now();
        let resp = loop {
            match self.http.post("http://localhost/reload").send().await {
                Ok(resp) => break resp,
                Err(e) if e.is_connect() && started.elapsed() < EDGE_START => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(e) => {
                    let socket = self.socket.display();
                    let why = format!("blokctl edge does not answer on {socket}: {e}");
                    return Err(AgentError::Edge(why));
                }
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let why = format!("blokctl edge refused the config ({status}): {text}");
            return Err(AgentError::Edge(why));
        }
        let read = resp.json::<EdgeReload>().await;
        let read = read.map_err(|e| AgentError::Edge(format!("blokctl edge /reload: {e}")))?;
        Ok(read
            .skipped_certificates
            .into_iter()
            .map(|c| format!("edge: no TLS for {}: {}", c.hosts.join(", "), c.message))
            .collect())
    }
}

/// What `POST /reload` answers.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EdgeReload {
    skipped_certificates: Vec<SkippedCert>,
}

#[derive(Debug, Deserialize)]
struct SkippedCert {
    hosts: Vec<String>,
    message: String,
}

/// Every address of the host, IPv6 included where it has it.
fn every_address() -> &'static str {
    match std::net::TcpListener::bind(("::", 0)) {
        Ok(_) => "[::]",
        Err(_) => "0.0.0.0",
    }
}

/// The `edge.json` of `blokctl edge` for what the control plane asked, with what a host of many apps
/// needs: one bad certificate leaves the others served, an app that restarts is waited for, an app
/// with no instance answers 503, and a slow answer is the app's own business.
fn edge_file(edge: &EdgeConfig, certs: &[EdgeCert], gates: &[GateSpec], socket: &Path) -> Value {
    let routes: Vec<_> = edge
        .routes
        .iter()
        .map(|r| {
            // No certificate here yet: `:80` proxies the host, as Caddy does.
            let has_cert = r
                .cert_id
                .as_ref()
                .is_some_and(|id| certs.iter().any(|c| c.id == *id));
            json!({ "hosts": [r.host], "upstreams": r.upstreams, "retryFor": "5s",
                    "redirectHttp": r.redirect_http && has_cert })
        })
        .collect();
    let certs: Vec<_> = certs
        .iter()
        .map(|c| json!({ "cert": c.chain_file, "key": c.key_file, "hosts": c.hostnames }))
        .collect();
    let mut file = json!({
        "listen": { "admin": format!("unix:{}", socket.display()) },
        "routes": routes,
        "certs": certs,
        "skipBadCerts": true,
        "responseTimeout": "1h",
        "challenges": edge.challenges,
    });
    // Left out when there is none: an edge from before gates refuses a field it does not know.
    if !gates.is_empty() {
        let gates = gates
            .iter()
            .map(|g| json!({ "listen": g.listen, "instance": g.instance }));
        file["gates"] = gates.collect();
    }
    file
}

/// The gates of `blokctl edge`, through its admin socket.
#[derive(Debug, Clone)]
struct SocketGates {
    http: reqwest::Client,
}

impl SocketGates {
    async fn answer(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let sent = request.send().await;
        sent.map_err(|e| AgentError::Edge(format!("blokctl edge gates: {e}")))
    }

    async fn order(&self, what: &str, body: Value) -> Result<reqwest::StatusCode> {
        let url = format!("http://localhost/gates/{what}");
        let status = self.answer(self.http.post(url).json(&body)).await?.status();
        if status.is_success() || status == reqwest::StatusCode::CONFLICT {
            return Ok(status);
        }
        let why = format!("blokctl edge gates/{what} {body} answered {status}");
        Err(AgentError::Edge(why))
    }
}

async fn read<T: serde::de::DeserializeOwned>(answer: reqwest::Response) -> Result<T> {
    let bad = |e| AgentError::Edge(format!("blokctl edge gates: {e}"));
    answer
        .error_for_status()
        .map_err(bad)?
        .json()
        .await
        .map_err(bad)
}

#[derive(Deserialize)]
struct GateList {
    gates: Vec<GateState>,
}

#[derive(Deserialize)]
struct HeldList {
    held: Vec<String>,
}

#[async_trait]
impl Gates for SocketGates {
    async fn list(&self) -> Result<Vec<GateState>> {
        let answer = self.answer(self.http.get("http://localhost/gates"));
        Ok(read::<GateList>(answer.await?).await?.gates)
    }

    async fn held(&self, wait: Duration) -> Result<Vec<String>> {
        let url = format!("http://localhost/gates/held?waitMs={}", wait.as_millis());
        let asked = self.http.get(url).timeout(wait + Duration::from_secs(5));
        Ok(read::<HeldList>(self.answer(asked).await?).await?.held)
    }

    async fn open(&self, listen: &str) -> Result<()> {
        self.order("open", json!({ "listen": listen })).await?;
        Ok(())
    }

    async fn shut(&self, listen: &str, idle: Duration) -> Result<bool> {
        let idle_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        let body = json!({ "listen": listen, "idleMs": idle_ms });
        Ok(self.order("shut", body).await?.is_success())
    }
}

#[derive(Debug, Deserialize)]
struct EdgeLoad {
    upstreams: Vec<EdgeUpstream>,
    /// Absent from an edge that is not restarted since an older `blokctl`.
    hosts: Option<Vec<HostTraffic>>,
}

#[derive(Debug, Deserialize)]
struct EdgeUpstream {
    address: String,
    requests: u64,
    inflight: u32,
}

/// Turns the edge's running totals into requests per second between two readings.
#[derive(Debug, Default)]
struct Rate {
    last: Option<Reading>,
}

/// When the totals were read, and each upstream's total and rate then.
#[derive(Debug)]
struct Reading {
    at: Instant,
    seen: HashMap<String, (u64, f64)>,
}

/// Two readings closer than this say too little: the rate of the reading before is kept.
const MIN_INTERVAL: Duration = Duration::from_secs(1);

impl Rate {
    /// The load at `now`. The first reading has nothing to compare with, so its rates are 0.
    fn read(
        &mut self,
        now: Instant,
        upstreams: Vec<EdgeUpstream>,
    ) -> HashMap<String, UpstreamLoad> {
        let elapsed = self.last.as_ref().map(|r| now.duration_since(r.at));
        let before = |address: &str| self.last.as_ref().and_then(|r| r.seen.get(address));
        let measure = |u: &EdgeUpstream| match elapsed {
            None => 0.0,
            Some(d) if d < MIN_INTERVAL => before(&u.address).map_or(0.0, |(_, rps)| *rps),
            Some(d) => {
                let total = before(&u.address).map_or(0, |(total, _)| *total);
                // A total that went down is an edge that started again: all of it is new.
                let new = u.requests.checked_sub(total).unwrap_or(u.requests);
                #[allow(clippy::cast_precision_loss)] // far below 2^52 requests in one interval
                let new = new as f64;
                new / d.as_secs_f64()
            }
        };
        let rates: Vec<f64> = upstreams.iter().map(measure).collect();
        if elapsed.is_none_or(|d| d >= MIN_INTERVAL) {
            let seen = upstreams
                .iter()
                .zip(&rates)
                .map(|(u, rps)| (u.address.clone(), (u.requests, *rps)))
                .collect();
            self.last = Some(Reading { at: now, seen });
        }
        upstreams
            .into_iter()
            .zip(rates)
            .map(|(u, rps)| {
                let inflight = f64::from(u.inflight);
                (u.address, UpstreamLoad { inflight, rps })
            })
            .collect()
    }
}

#[async_trait]
impl Edge for FileEdge {
    async fn apply(&self, edge: &EdgeConfig, certs: &[EdgeCert], gates: &[GateSpec]) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            shared_dir(dir, self.owner)?;
        }
        let certs = self.place_certs(certs)?;
        let mut doc = edge_file(edge, &certs, gates, &self.socket);
        let (any, (https, http)) = (every_address(), self.ports);
        doc["listen"]["https"] = format!("{any}:{https}").into();
        doc["listen"]["http"] = format!("{any}:{http}").into();
        let text = serde_json::to_vec_pretty(&doc)?;
        write_owned(&self.path, &text, 0o600, self.owner)?;
        let skipped = self.reload().await?;
        *self.skipped.lock().unwrap_or_else(PoisonError::into_inner) = skipped;
        self.sweep_certs(&certs)
    }

    fn gates(&self) -> Option<std::sync::Arc<dyn Gates>> {
        let http = self.http.clone();
        Some(std::sync::Arc::new(SocketGates { http }))
    }

    /// The edge starts from its file, so it holds the config whenever it answers.
    async fn holds_config(&self) -> bool {
        let asked = self.http.get("http://localhost/health").send().await;
        asked.is_ok_and(|r| r.status().is_success())
    }

    fn problems(&self) -> Vec<String> {
        self.skipped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn host_traffic(&self) -> Option<Vec<HostTraffic>> {
        self.load().await?.hosts
    }

    /// Empty while the edge does not answer; the next reading then covers the whole gap.
    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad> {
        let Some(load) = self.load().await else {
            return HashMap::new();
        };
        self.rate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read(Instant::now(), load.upstreams)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Caddy that answers every request 200 on a Unix socket and records what it was asked.
    fn fake_caddy(path: &std::path::Path) -> Result<std::sync::Arc<std::sync::Mutex<String>>> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::UnixListener::bind(path)?;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let log = std::sync::Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut buf = vec![0; 65536];
                let n = conn.read(&mut buf).await.unwrap_or(0);
                if let Ok(mut seen) = log.lock() {
                    seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
                let _ = conn
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        Ok(seen)
    }

    #[tokio::test]
    async fn a_host_without_an_edge_takes_only_a_config_without_routes() {
        let mut edge = EdgeConfig::default();
        assert!(NoEdge.apply(&edge, &[], &[]).await.is_ok());
        assert!(NoEdge.holds_config().await && NoEdge.problems().is_empty());
        edge.routes.push(blok_cloud_core::types::Route {
            host: "shop.example.com".to_owned(),
            app: "shop".to_owned(),
            upstreams: Vec::new(),
            cert_id: None,
            redirect_http: false,
        });
        assert!(NoEdge.apply(&edge, &[], &[]).await.is_err());
    }

    #[tokio::test]
    async fn caddy_is_driven_over_its_socket() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("blok-agent-caddy-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let sock = dir.join("admin.sock");
        let _ = std::fs::remove_file(&sock);
        let edge = CaddyEdge::new(&format!("unix/{}", sock.display()))?;
        assert!(!edge.holds_config().await, "no Caddy yet");
        let seen = fake_caddy(&sock)?;
        edge.apply(&EdgeConfig::default(), &[], &[]).await?;
        assert!(edge.holds_config().await);
        let asked = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(asked.starts_with("POST /load HTTP/1.1\r\n"), "{asked}");
        assert!(asked.contains("host: localhost\r\n"), "{asked}");
        assert!(asked.contains("GET /id/blok HTTP/1.1\r\n"), "{asked}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    fn upstream(address: &str, requests: u64, inflight: u32) -> EdgeUpstream {
        EdgeUpstream {
            address: address.to_owned(),
            requests,
            inflight,
        }
    }

    #[test]
    fn the_rate_is_the_requests_between_two_readings() {
        let mut rate = Rate::default();
        let start = Instant::now();
        let at = |secs: f64| start + Duration::from_secs_f64(secs);
        let load = |inflight: f64, rps: f64| UpstreamLoad { inflight, rps };
        // Nothing to compare with: the total may be days old.
        let first = rate.read(at(0.0), vec![upstream("a:1", 5000, 2)]);
        assert_eq!(first["a:1"], load(2.0, 0.0));
        // 400 requests in 10 s; an instance that just joined counts from 0.
        let second = rate.read(
            at(10.0),
            vec![upstream("a:1", 5400, 3), upstream("b:1", 50, 0)],
        );
        assert_eq!(second["a:1"], load(3.0, 40.0));
        assert_eq!(second["b:1"], load(0.0, 5.0));
        // Too soon: the same rate, a fresh in-flight count, and the interval keeps its start.
        let soon = rate.read(at(10.2), vec![upstream("a:1", 5410, 7)]);
        assert_eq!(soon["a:1"], load(7.0, 40.0));
        let third = rate.read(at(20.0), vec![upstream("a:1", 5500, 0)]);
        assert_eq!(third["a:1"], load(0.0, 10.0));
        // The edge started again and has served 30 since.
        let restarted = rate.read(at(30.0), vec![upstream("a:1", 30, 0)]);
        assert_eq!(restarted["a:1"], load(0.0, 3.0));
    }

    #[tokio::test]
    async fn an_edge_that_does_not_answer_has_no_load() -> Result<()> {
        let edge = FileEdge::new("/nonexistent/edge.json")?;
        assert!(edge.upstream_load().await.is_empty());
        Ok(())
    }
}
