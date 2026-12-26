//! Enrollment and the agent's identity on disk: a P-256 key and its CSR for the mTLS certificate,
//! a `WireGuard` (`x25519`) key pair, and after `POST /agent/v1/enroll` the agent token, certificate and
//! CA. Secrets (token, keys) are written `0600` in a `0700` folder.

use std::path::{Path, PathBuf};

use blok_cloud_core::types::{EnrollRequest, HostFacts};
use serde::{Deserialize, Serialize};

use crate::fsutil::{private_dir, write_atomic, write_secret};
use crate::{AgentError, Result};

/// What the agent knows about itself after enrollment (`identity.json`, not secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub host_id: String,
    pub mesh_address: String,
    pub control_url: String,
}

/// The agent's data folder (`/var/lib/blok-agent` on a host).
#[derive(Debug, Clone)]
pub struct DataDir {
    root: PathBuf,
}

impl DataDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn identity(&self) -> PathBuf {
        self.root.join("identity.json")
    }
    pub fn token(&self) -> PathBuf {
        self.root.join("agent.token")
    }
    pub fn tls_key(&self) -> PathBuf {
        self.root.join("agent.key.pem")
    }
    pub fn tls_cert(&self) -> PathBuf {
        self.root.join("agent.crt.pem")
    }
    pub fn ca(&self) -> PathBuf {
        self.root.join("ca.pem")
    }
    pub fn wg_private(&self) -> PathBuf {
        self.root.join("wg.key")
    }
    pub fn wg_public(&self) -> PathBuf {
        self.root.join("wg.pub")
    }
    pub fn ledger(&self) -> PathBuf {
        self.root.join("ledger")
    }

    /// The apps' log lines ([`crate::history`]).
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Sealed copies of environments and certificates ([`crate::saved`]).
    pub fn saved(&self) -> PathBuf {
        self.root.join("saved")
    }

    /// The stored identity, when the host is enrolled.
    pub fn load_identity(&self) -> Result<Identity> {
        let bytes = std::fs::read(self.identity()).map_err(|e| {
            AgentError::Invalid(format!(
                "{} is not enrolled ({e}): run `blokctl agent enroll` first",
                self.root.display()
            ))
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// The agent token.
    pub fn load_token(&self) -> Result<String> {
        Ok(std::fs::read_to_string(self.token())?.trim().to_owned())
    }
}

/// Fresh keys for enrollment.
#[derive(Debug)]
pub struct Keys {
    pub tls_key_pem: String,
    pub csr_pem: String,
    pub wg_private: String,
    pub wg_public: String,
}

/// A P-256 key with its CSR (CN `blok-agent`) and an `x25519` `WireGuard` key pair, base64 as `wg` prints.
pub fn generate_keys(wg_keygen: WgKeygen) -> Result<Keys> {
    let tls = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| AgentError::Tls(e.to_string()))?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())
        .map_err(|e| AgentError::Tls(e.to_string()))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "blok-agent");
    let csr_pem = params
        .serialize_request(&tls)
        .and_then(|csr| csr.pem())
        .map_err(|e| AgentError::Tls(e.to_string()))?;
    let (wg_private, wg_public) = wg_keygen()?;
    Ok(Keys {
        tls_key_pem: tls.serialize_pem(),
        csr_pem,
        wg_private,
        wg_public,
    })
}

/// A `WireGuard` key pair (private, public), base64 as `wg` prints, made by `wg genkey` and
/// `wg pubkey` (wireguard-tools, which bootstrap installs). The private key goes through stdin and
/// pipes only, never argv or a file.
pub fn wireguard_keypair() -> Result<(String, String)> {
    let private = run_wg(&["genkey"], None)?;
    let public = run_wg(&["pubkey"], Some(&private))?;
    Ok((private, public))
}

/// One `wg` call: its trimmed stdout, or an error naming the subcommand.
fn run_wg(args: &[&str], stdin: Option<&str>) -> Result<String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let what = format!("wg {}", args.join(" "));
    let mut child = Command::new("wg")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AgentError::Invalid(format!("{what}: {e} (install wireguard-tools)")))?;
    if let (Some(mut pipe), Some(text)) = (child.stdin.take(), stdin) {
        pipe.write_all(text.as_bytes())
            .map_err(|e| AgentError::Invalid(format!("{what}: {e}")))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| AgentError::Invalid(format!("{what}: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || text.is_empty() {
        return Err(AgentError::Invalid(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(text)
}

/// Makes a `WireGuard` key pair: `wireguard_keypair` on a host, a fake in tests.
pub type WgKeygen = fn() -> Result<(String, String)>;

/// Enrolls this host: fresh keys, `POST /agent/v1/enroll` with the one-time token, then the
/// token, certificate, CA and identity written to `data`. Refuses a folder already enrolled.
pub async fn enroll(
    data: &DataDir,
    http: &reqwest::Client,
    control_url: &str,
    token: &str,
    facts: HostFacts,
) -> Result<Identity> {
    enroll_with(data, http, control_url, token, facts, wireguard_keypair).await
}

/// `enroll` with the `WireGuard` key maker given.
pub async fn enroll_with(
    data: &DataDir,
    http: &reqwest::Client,
    control_url: &str,
    token: &str,
    facts: HostFacts,
    wg_keygen: WgKeygen,
) -> Result<Identity> {
    if !token.starts_with("bke_") {
        return Err(AgentError::Invalid(
            "the enrollment token starts with bke_".into(),
        ));
    }
    if data.identity().exists() {
        return Err(AgentError::Invalid(format!(
            "{} is already enrolled; remove it to enroll again",
            data.root.display()
        )));
    }
    private_dir(&data.root)?;
    let keys = generate_keys(wg_keygen)?;
    let request = EnrollRequest {
        token: token.to_owned(),
        csr_pem: keys.csr_pem.clone(),
        wg_public_key: keys.wg_public.clone(),
        facts,
    };
    let reply = crate::control::enroll(http, control_url, &request).await?;
    if !reply.agent_token.starts_with("bka_") {
        return Err(AgentError::Control(
            "the agent token does not start with bka_".into(),
        ));
    }
    write_secret(&data.tls_key(), keys.tls_key_pem.as_bytes())?;
    write_secret(&data.wg_private(), keys.wg_private.as_bytes())?;
    write_atomic(&data.wg_public(), keys.wg_public.as_bytes(), 0o644)?;
    write_secret(&data.token(), reply.agent_token.as_bytes())?;
    write_atomic(&data.tls_cert(), reply.cert_pem.as_bytes(), 0o644)?;
    write_atomic(&data.ca(), reply.ca_pem.as_bytes(), 0o644)?;
    let control = if reply.control_url.is_empty() {
        control_url.to_owned()
    } else {
        reply.control_url.clone()
    };
    let identity = Identity {
        host_id: reply.host_id,
        mesh_address: reply.mesh_address,
        control_url: control,
    };
    write_atomic(
        &data.identity(),
        &serde_json::to_vec_pretty(&identity)?,
        0o644,
    )?;
    Ok(identity)
}
