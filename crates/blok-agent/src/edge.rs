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
use crate::render::{EdgeCert, caddy_json};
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
}

/// Caddy through its admin API (`http://127.0.0.1:2019`).
#[derive(Debug, Clone)]
pub struct CaddyEdge {
    admin: String,
    http: reqwest::Client,
}

impl CaddyEdge {
    pub fn new(admin: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| AgentError::Edge(e.to_string()))?;
        Ok(Self {
            admin: admin.trim_end_matches('/').to_owned(),
            http,
        })
    }

    fn admin_listen(&self) -> String {
        self.admin
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .to_owned()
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
        let body = caddy_json(edge, certs, &self.admin_listen());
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
}

/// Writes the edge config to a file (atomically) for `blokctl edge`. Certificates go to `0600`
/// files beside it and the config names them. It counts no load (reports 0).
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
        let dir = self
            .path
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
            .join("edge-certs");
        let mut listed = Vec::new();
        for cert in certs {
            crate::check_id("cert", &cert.id)?;
            let chain = dir.join(format!("{}.crt.pem", cert.id));
            let key = dir.join(format!("{}.key.pem", cert.id));
            crate::fsutil::private_dir(&dir)?;
            write_atomic(&chain, cert.chain_pem.as_bytes(), 0o600)?;
            write_atomic(&key, cert.key_pem.as_bytes(), 0o600)?;
            listed.push(json!({ "id": cert.id, "hostnames": cert.hostnames,
                                "chainFile": chain, "keyFile": key }));
        }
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
    use std::os::unix::fs::PermissionsExt as _;

    #[tokio::test]
    async fn file_edge_writes_config_and_private_certs() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("blok-agent-edge-{}", std::process::id()));
        let edge = FileEdge::new(dir.join("edge.json"));
        let cert = EdgeCert {
            id: "crt_1".into(),
            hostnames: vec!["a.test".into()],
            chain_pem: "C".into(),
            key_pem: "K".into(),
        };
        edge.apply(&EdgeConfig::default(), &[cert]).await?;
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("edge.json"))?)?;
        assert_eq!(doc["certs"][0]["id"], "crt_1");
        let key = dir.join("edge-certs/crt_1.key.pem");
        assert_eq!(std::fs::metadata(&key)?.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
