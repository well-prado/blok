//! The edge in front of the instances. [`CaddyEdge`] loads a whole config through Caddy's admin API;
//! [`FileEdge`] writes `edge.json` for `blokctl edge` (CLOUD-46), which swaps it without a restart.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::types::EdgeConfig;
use serde::Deserialize;
use serde_json::json;

use crate::fsutil::write_atomic;
use blok_cloud_core::render::{CADDY_ADMIN_ORIGIN, CADDY_CONFIG_ID, caddy_json};

use crate::render::{EdgeCert, render_err};
use crate::{AgentError, Result};

/// Load on one upstream (`host:port`), as the edge sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UpstreamLoad {
    pub inflight: f64,
    pub rps: f64,
}

/// What the reconciler asks of the edge.
#[async_trait]
pub trait Edge: Send + Sync {
    /// Serves `edge` with `certs` from now on, without dropping requests in flight.
    async fn apply(&self, edge: &EdgeConfig, certs: &[EdgeCert]) -> Result<()>;
    /// Requests in flight (and per second, when the edge counts them) per upstream.
    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad>;
    /// Whether the edge still serves what [`Self::apply`] gave it. `false` (it restarted and came
    /// back empty) makes the reconciler apply it again.
    async fn holds_config(&self) -> bool {
        true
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
    async fn apply(&self, edge: &EdgeConfig, certs: &[EdgeCert]) -> Result<()> {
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

/// Writes the edge config to a file (atomically) for `blokctl edge`, naming the `0600` certificate
/// files the reconciler wrote. It counts no load (reports 0).
#[derive(Debug, Clone)]
pub struct FileEdge {
    path: PathBuf,
}

impl FileEdge {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

#[async_trait]
impl Edge for FileEdge {
    async fn apply(&self, edge: &EdgeConfig, certs: &[EdgeCert]) -> Result<()> {
        let listed: Vec<_> = certs
            .iter()
            .map(|c| {
                json!({ "id": c.id, "hostnames": c.hostnames,
                             "chainFile": c.chain_file, "keyFile": c.key_file })
            })
            .collect();
        let doc = json!({ "routes": edge.routes, "challenges": edge.challenges, "certs": listed });
        write_atomic(&self.path, &serde_json::to_vec_pretty(&doc)?, 0o644)
    }

    async fn upstream_load(&self) -> HashMap<String, UpstreamLoad> {
        HashMap::new()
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
    async fn caddy_is_driven_over_its_socket() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("blok-agent-caddy-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let sock = dir.join("admin.sock");
        let _ = std::fs::remove_file(&sock);
        let edge = CaddyEdge::new(&format!("unix/{}", sock.display()))?;
        assert!(!edge.holds_config().await, "no Caddy yet");
        let seen = fake_caddy(&sock)?;
        edge.apply(&EdgeConfig::default(), &[]).await?;
        assert!(edge.holds_config().await);
        let asked = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(asked.starts_with("POST /load HTTP/1.1\r\n"), "{asked}");
        assert!(asked.contains("host: localhost\r\n"), "{asked}");
        assert!(asked.contains("GET /id/blok HTTP/1.1\r\n"), "{asked}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn file_edge_writes_config_naming_cert_files() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("blok-agent-edge-{}", std::process::id()));
        let edge = FileEdge::new(dir.join("edge.json"));
        let cert = EdgeCert {
            id: "crt_1".into(),
            hostnames: vec!["a.test".into()],
            chain_file: dir.join("crt_1.crt.pem"),
            key_file: dir.join("crt_1.key.pem"),
        };
        edge.apply(&EdgeConfig::default(), &[cert]).await?;
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("edge.json"))?)?;
        assert_eq!(doc["certs"][0]["id"], "crt_1");
        assert!(
            doc["certs"][0]["keyFile"]
                .as_str()
                .is_some_and(|k| k.ends_with("crt_1.key.pem"))
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
