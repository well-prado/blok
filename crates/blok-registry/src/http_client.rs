//! Remote HTTP/HTTPS CDN registry client (`HttpRegistryClient`) for `install` and `publish`.
//!
//! Uses `reqwest` with `rustls-tls` (zero native OpenSSL dependency). Every downloaded artifact
//! passes SRI SHA-256 + optional Sigstore provenance verification before touching disk.

use std::path::Path;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory, NodeContract, Sha256Digest, WasiComponentManifestV1};
use serde::{Deserialize, Serialize};

use crate::integrity::compute_digest;
use crate::layer1::{
    InstallPackageReport, PackageArtifact, PackageRef, persist_verified_artifact,
    sanitize_package_dir,
};
use crate::lockfile::{PackageKind, ProvenanceRecord, io_err};

/// Configuration for a remote HTTP/HTTPS Blok package registry (e.g. Cloudflare R2 / S3 CDN).
#[derive(Debug, Clone)]
pub struct HttpRegistryConfig {
    pub base_url: String,
    pub bearer_token: Option<String>,
    pub timeout_secs: u64,
}

impl HttpRegistryConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            bearer_token: None,
            timeout_secs: 30,
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }
}

/// Wire metadata returned by `GET /v1/packages/<slug>/<version>/package.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePackageManifest {
    pub name: String,
    pub version: String,
    pub kind: PackageKind,
    pub runtime: String,
    pub integrity: Sha256Digest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceRecord>,
    pub contract: NodeContract,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasi_manifest: Option<WasiComponentManifestV1>,
}

/// Wire payload accepted by `POST /v1/packages` when publishing a new package version.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishPackageRequest {
    pub manifest: RemotePackageManifest,
    pub artifact_hex: String,
}

/// Summary returned after publishing a package to a remote registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishReport {
    pub name: String,
    pub version: String,
    pub integrity: Sha256Digest,
    pub registry_url: String,
}

/// Async HTTP/HTTPS registry client supporting both `install` (CDN download) and `publish`.
#[derive(Debug, Clone)]
pub struct HttpRegistryClient {
    config: HttpRegistryConfig,
    http: reqwest::Client,
}

const MAX_ARTIFACT_BYTES: usize = 32 * 1024 * 1024;

impl HttpRegistryClient {
    pub fn new(config: HttpRegistryConfig) -> Result<Self, BlokError> {
        if config.bearer_token.is_some()
            && !config.base_url.starts_with("https://")
            && !is_loopback_http(&config.base_url)
        {
            return Err(BlokError::new(
                "registry_insecure_transport",
                format!(
                    "Refusing to send bearer token over plaintext HTTP to \"{}\"; use https://.",
                    config.base_url
                ),
                "registry.http",
                ErrorCategory::Configuration,
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .user_agent("blokctl/3.0")
            .build()
            .map_err(|e| {
                BlokError::new(
                    "registry_http_init",
                    format!("Failed to initialize HTTP registry client: {e}"),
                    "registry.http",
                    ErrorCategory::Configuration,
                )
            })?;
        Ok(Self { config, http })
    }

    /// Downloads a package manifest + binary from the remote HTTP/HTTPS registry.
    pub async fn fetch_artifact(&self, pkg: &PackageRef) -> Result<PackageArtifact, BlokError> {
        let slug = sanitize_package_dir(&pkg.name);
        let version = crate::layer1::validate_path_segment(
            pkg.version.as_deref().unwrap_or("latest"),
            "registry.http",
        )?;
        let base = format!("{}/v1/packages/{slug}/{version}", self.config.base_url);
        let manifest_url = format!("{base}/package.json");
        let wasm_url = format!("{base}/component.wasm");

        let meta_resp = self
            .attach_auth(self.http.get(&manifest_url))
            .send()
            .await
            .map_err(|e| http_err("fetch manifest", &manifest_url, &e))?;
        if !meta_resp.status().is_success() {
            return Err(BlokError::new(
                "registry_package_not_found",
                format!(
                    "Registry returned HTTP {} for \"{}@{version}\" ({manifest_url}).",
                    meta_resp.status(),
                    pkg.name
                ),
                "registry.http",
                ErrorCategory::NotFound,
            ));
        }
        let manifest: RemotePackageManifest = meta_resp.json().await.map_err(|e| {
            BlokError::invalid_input(
                format!("Invalid remote package.json from {manifest_url}: {e}"),
                "registry.http",
            )
        })?;

        let bytes = self.fetch_binary(&wasm_url).await?;

        Ok(PackageArtifact {
            name: manifest.name,
            version: manifest.version,
            kind: manifest.kind,
            runtime: manifest.runtime,
            source_url: wasm_url,
            integrity: manifest.integrity,
            provenance: manifest.provenance,
            contract: manifest.contract,
            wasi_manifest: manifest.wasi_manifest,
            bytes,
        })
    }

    async fn fetch_binary(&self, wasm_url: &str) -> Result<Vec<u8>, BlokError> {
        let bin_resp = self
            .attach_auth(self.http.get(wasm_url))
            .send()
            .await
            .map_err(|e| http_err("fetch artifact", wasm_url, &e))?;
        if !bin_resp.status().is_success() {
            return Err(BlokError::new(
                "registry_artifact_not_found",
                format!(
                    "Registry returned HTTP {} fetching artifact {wasm_url}.",
                    bin_resp.status()
                ),
                "registry.http",
                ErrorCategory::Dependency,
            ));
        }
        if bin_resp
            .content_length()
            .is_some_and(|len| len > MAX_ARTIFACT_BYTES as u64)
        {
            return Err(BlokError::new(
                "registry_artifact_too_large",
                format!("Artifact {wasm_url} exceeds max size ({MAX_ARTIFACT_BYTES} bytes)."),
                "registry.http",
                ErrorCategory::Validation,
            ));
        }
        let bytes = bin_resp
            .bytes()
            .await
            .map_err(|e| http_err("read artifact bytes", wasm_url, &e))?
            .to_vec();
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(BlokError::new(
                "registry_artifact_too_large",
                format!("Artifact {wasm_url} exceeds max size ({MAX_ARTIFACT_BYTES} bytes)."),
                "registry.http",
                ErrorCategory::Validation,
            ));
        }
        Ok(bytes)
    }

    /// Downloads, verifies SRI SHA-256 + provenance, writes `.blok/packages/`, and updates `blok.lock`.
    pub async fn install_remote(
        &self,
        project_dir: &Path,
        pkg: &PackageRef,
        require_provenance: bool,
    ) -> Result<InstallPackageReport, BlokError> {
        let artifact = self.fetch_artifact(pkg).await?;
        persist_verified_artifact(project_dir, artifact, require_provenance)
    }

    /// Publishes an immutable verified package artifact to `POST /v1/packages`.
    pub async fn publish_artifact(
        &self,
        artifact: &PackageArtifact,
    ) -> Result<PublishReport, BlokError> {
        let computed = compute_digest(&artifact.bytes);
        if computed != artifact.integrity {
            return Err(BlokError::new(
                "registry_integrity_mismatch",
                format!(
                    "Refusing to publish \"{}\": digest mismatch (expected {}, computed {computed}).",
                    artifact.name, artifact.integrity
                ),
                "registry.http",
                ErrorCategory::Validation,
            ));
        }
        let url = format!("{}/v1/packages", self.config.base_url);
        let payload = PublishPackageRequest {
            manifest: RemotePackageManifest {
                name: artifact.name.clone(),
                version: artifact.version.clone(),
                kind: artifact.kind,
                runtime: artifact.runtime.clone(),
                integrity: computed.clone(),
                provenance: artifact.provenance.clone(),
                contract: artifact.contract.clone(),
                wasi_manifest: artifact.wasi_manifest.clone(),
            },
            artifact_hex: encode_hex(&artifact.bytes),
        };
        let resp = self
            .attach_auth(self.http.post(&url).json(&payload))
            .send()
            .await
            .map_err(|e| http_err("publish", &url, &e))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(BlokError::new(
                "registry_publish_failed",
                format!("Registry rejected publish with HTTP {status}: {body}"),
                "registry.http",
                ErrorCategory::Permission,
            ));
        }
        Ok(PublishReport {
            name: artifact.name.clone(),
            version: artifact.version.clone(),
            integrity: computed,
            registry_url: url,
        })
    }

    fn attach_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.config.bearer_token {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }
}

fn is_loopback_http(url: &str) -> bool {
    url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost")
        || url.starts_with("http://[::1]")
}

/// Loads a publishable package directory (`package.json` + `component.wasm`) and verifies its SRI digest.
pub fn load_publishable_dir(dir: &Path) -> Result<PackageArtifact, BlokError> {
    let meta_raw = std::fs::read_to_string(dir.join("package.json"))
        .map_err(|e| io_err("read package.json", &e))?;
    let manifest: RemotePackageManifest = serde_json::from_str(&meta_raw).map_err(|e| {
        BlokError::invalid_input(format!("Invalid package.json: {e}"), "registry.publish")
    })?;
    let bytes =
        std::fs::read(dir.join("component.wasm")).map_err(|e| io_err("read component.wasm", &e))?;
    let computed = compute_digest(&bytes);
    if computed != manifest.integrity {
        return Err(BlokError::new(
            "registry_integrity_mismatch",
            format!(
                "Package \"{}\" component.wasm digest mismatch (manifest {}, computed {computed}).",
                manifest.name, manifest.integrity
            ),
            "registry.publish",
            ErrorCategory::Validation,
        ));
    }
    Ok(PackageArtifact {
        name: manifest.name,
        version: manifest.version,
        kind: manifest.kind,
        runtime: manifest.runtime,
        source_url: format!("file://{}", dir.display()),
        integrity: computed,
        provenance: manifest.provenance,
        contract: manifest.contract,
        wasi_manifest: manifest.wasi_manifest,
        bytes,
    })
}

pub fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn decode_hex(hex: &str) -> Result<Vec<u8>, BlokError> {
    #[allow(clippy::manual_is_multiple_of)]
    if hex.len() % 2 != 0 {
        return Err(BlokError::invalid_input(
            "Odd-length hex payload.",
            "registry.http",
        ));
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let s = std::str::from_utf8(pair)
            .map_err(|_| BlokError::invalid_input("Non-UTF8 hex.", "registry.http"))?;
        let val = u8::from_str_radix(s, 16)
            .map_err(|_| BlokError::invalid_input("Invalid hex byte.", "registry.http"))?;
        out.push(val);
    }
    Ok(out)
}

fn http_err(op: &str, url: &str, err: &reqwest::Error) -> BlokError {
    BlokError::new(
        "registry_http_error",
        format!("Registry HTTP error during {op} ({url}): {err}"),
        "registry.http",
        ErrorCategory::Dependency,
    )
}
