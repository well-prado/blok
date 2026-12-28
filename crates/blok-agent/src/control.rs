//! The control plane's agent routes (`docs/hosts.md`): heartbeat, instance env, certs, logs and
//! enrollment. Every call after enrollment sends `Authorization: Bearer bka_…`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::sandbox::{SandboxList, SandboxReport, SandboxSecrets};
use blok_cloud_core::types::{EnrollReply, EnrollRequest, HeartbeatReply, Inventory};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::history::HistoryPage;
use crate::{AgentError, Result, check_id};

/// One log line answered to a log request.
pub use blok_cloud_core::types::OutputLine as LogLine;

/// `GET /agent/v1/certs/:id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertBundle {
    pub chain_pem: String,
    pub key_pem: String,
    pub version: u64,
}

/// What a builder fetches a repository with.
#[derive(Clone, Default, Deserialize)]
pub struct GitAuth {
    /// The HTTP header; empty when the repository has to be public.
    pub header: String,
    /// The certificate of the Git server's own authority, in PEM, when it is not a public one.
    #[serde(default)]
    pub ca: Option<String>,
}

/// Without the header: it opens the repository (BLOK-712).
impl std::fmt::Debug for GitAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAuth")
            .field("header", &"[REDACTED]")
            .field("ca", &self.ca)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct EnvReply {
    env: BTreeMap<String, String>,
}

/// What the agent asks of the control plane once enrolled.
#[async_trait]
pub trait Control: Send + Sync {
    /// `POST /agent/v1/heartbeat`.
    async fn heartbeat(&self, inventory: &Inventory) -> Result<HeartbeatReply>;
    /// `GET /agent/v1/instances/:id/env`.
    async fn instance_env(&self, instance: &str) -> Result<BTreeMap<String, String>>;
    /// `GET /agent/v1/certs/:id`.
    async fn cert(&self, cert: &str) -> Result<CertBundle>;
    /// `POST /agent/v1/logs/:id`.
    async fn post_logs(&self, request: &str, lines: &[LogLine]) -> Result<()>;
    /// `POST /agent/v1/logs/:id`, for a request with `history`.
    async fn post_history(&self, request: &str, page: &HistoryPage) -> Result<()>;
    /// `GET /agent/v1/builds/:id/git-auth`: what a private repository is fetched with.
    async fn git_auth(&self, build: &str) -> Result<GitAuth>;
}

/// [`Control`] over HTTPS.
#[derive(Debug, Clone)]
pub struct HttpControl {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl HttpControl {
    /// A client for `base` (`https://cloud.example.com`) with the agent token.
    pub fn new(base: &str, token: &str) -> Result<Self> {
        Ok(Self::with_client(base, token, default_client()?))
    }

    /// Same, with a given HTTP client (tests pass one without proxies).
    pub fn with_client(base: &str, token: &str, http: reqwest::Client) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            http,
        }
    }

    async fn answer_log_request(&self, id: &str, body: &(impl Serialize + Sync)) -> Result<()> {
        check_id("log request", id)?;
        let url = format!("{}/agent/v1/logs/{id}", self.base);
        let _: serde_json::Value = self.send(self.http.post(url).json(body)).await?;
        Ok(())
    }

    async fn send<T: DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T> {
        let resp = req
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| AgentError::Unreachable(e.to_string()))?;
        decode(resp).await
    }
}

/// The agent's HTTP client: 30 s timeout (10 s to connect), system proxies honored.
pub fn default_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .user_agent(format!("blok-agent/{}", crate::AGENT_VERSION))
        .build()
        .map_err(|e| AgentError::Control(e.to_string()))
}

async fn decode<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    let status = resp.status();
    let url = resp.url().path().to_owned();
    let body = resp
        .bytes()
        .await
        .map_err(|e| AgentError::Unreachable(e.to_string()))?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        let text: String = text.chars().take(300).collect();
        let why = format!("{url} answered {status}: {text}");
        // Asked too often is no answer about what was asked: it is asked again later (CLOUD-273).
        let later = status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
        return Err(if later {
            AgentError::Unreachable(why)
        } else {
            AgentError::Control(why)
        });
    }
    serde_json::from_slice(&body)
        .map_err(|e| AgentError::Control(format!("{url}: unexpected answer: {e}")))
}

#[async_trait]
impl Control for HttpControl {
    async fn heartbeat(&self, inventory: &Inventory) -> Result<HeartbeatReply> {
        let url = format!("{}/agent/v1/heartbeat", self.base);
        self.send(self.http.post(url).json(inventory)).await
    }

    async fn instance_env(&self, instance: &str) -> Result<BTreeMap<String, String>> {
        check_id("instance", instance)?;
        let url = format!("{}/agent/v1/instances/{instance}/env", self.base);
        let reply: EnvReply = self.send(self.http.get(url)).await?;
        Ok(reply.env)
    }

    async fn cert(&self, cert: &str) -> Result<CertBundle> {
        check_id("cert", cert)?;
        let url = format!("{}/agent/v1/certs/{cert}", self.base);
        self.send(self.http.get(url)).await
    }

    async fn post_logs(&self, request: &str, lines: &[LogLine]) -> Result<()> {
        self.answer_log_request(request, &serde_json::json!({ "lines": lines }))
            .await
    }

    async fn post_history(&self, request: &str, page: &HistoryPage) -> Result<()> {
        self.answer_log_request(request, page).await
    }

    async fn git_auth(&self, build: &str) -> Result<GitAuth> {
        check_id("build", build)?;
        let url = format!("{}/agent/v1/builds/{build}/git-auth", self.base);
        self.send(self.http.get(url)).await
    }
}

/// What a host of sandboxes asks of the control plane (BLOK Cloud ADR 0057).
#[async_trait]
pub trait SandboxControl: Send + Sync {
    /// `GET /agent/v1/sandboxes?after=<revision>`: answered at once when the list changed since, else
    /// after some seconds with the same revision.
    async fn sandboxes(&self, after: Option<u64>) -> Result<SandboxList>;
    /// `GET /agent/v1/sandboxes/:id/start`.
    async fn sandbox_secrets(&self, id: &str) -> Result<SandboxSecrets>;
    /// `POST /agent/v1/sandboxes/reports`.
    async fn report_sandboxes(&self, reports: &[SandboxReport]) -> Result<()>;
}

#[async_trait]
impl SandboxControl for HttpControl {
    async fn sandboxes(&self, after: Option<u64>) -> Result<SandboxList> {
        let mut request = self.http.get(format!("{}/agent/v1/sandboxes", self.base));
        if let Some(after) = after {
            request = request.query(&[("after", after)]);
        }
        self.send(request).await
    }

    async fn sandbox_secrets(&self, id: &str) -> Result<SandboxSecrets> {
        check_id("sandbox", id)?;
        let url = format!("{}/agent/v1/sandboxes/{id}/start", self.base);
        self.send(self.http.get(url)).await
    }

    async fn report_sandboxes(&self, reports: &[SandboxReport]) -> Result<()> {
        let url = format!("{}/agent/v1/sandboxes/reports", self.base);
        let body = serde_json::json!({ "reports": reports });
        let _: serde_json::Value = self.send(self.http.post(url).json(&body)).await?;
        Ok(())
    }
}

/// `POST /agent/v1/enroll` with the one-time token (no bearer yet).
pub async fn enroll(
    http: &reqwest::Client,
    base: &str,
    request: &EnrollRequest,
) -> Result<EnrollReply> {
    let url = format!("{}/agent/v1/enroll", base.trim_end_matches('/'));
    let resp = http
        .post(url)
        .json(request)
        .send()
        .await
        .map_err(|e| AgentError::Control(e.to_string()))?;
    decode(resp).await
}
