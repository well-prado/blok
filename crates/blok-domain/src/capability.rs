//! Operational capability and WASI Component Model manifests (ADR 0003 & ADR 0001).
//!
//! Single source of truth shared across Core, WASI host, gRPC `ListNodes`, and Rust SDK.

use serde::{Deserialize, Serialize};

use crate::ids::Sha256Digest;

pub const CAPABILITY_MANIFEST_VERSION: &str = "1";
pub const WASI_COMPONENT_MANIFEST_VERSION: &str = "1";
pub const WASI_COMPONENT_WIT_PACKAGE: &str = "blok:runtime";
pub const WASI_COMPONENT_WIT_WORLD: &str = "blok-node";
pub const WASI_COMPONENT_WASI_VERSION: &str = "0.2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityEffect {
    Read,
    Write,
    Network,
    Filesystem,
    Process,
    Secret,
    Streaming,
    Destructive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityClassification {
    AgentCompatible,
    TrustedLegacy,
    DeniedToAgents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityDeterminism {
    Deterministic,
    TimeDependent,
    Random,
    External,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityIdempotency {
    Idempotent,
    ConditionallyIdempotent,
    NonIdempotent,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityMaturity {
    Stable,
    Beta,
    Experimental,
    Deprecated,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilityResourceBounds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
}

/// Language-neutral operational risk metadata for nodes and workflows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityManifestV1 {
    pub version: String,
    pub classification: CapabilityClassification,
    #[serde(default)]
    pub effects: Vec<CapabilityEffect>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Opaque secret reference NAMES only — never secret values.
    #[serde(default)]
    pub secrets: Vec<String>,
    pub determinism: CapabilityDeterminism,
    pub idempotency: CapabilityIdempotency,
    pub maturity: CapabilityMaturity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<CapabilityResourceBounds>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtimes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<String>,
}

/// Fail-closed assessment for agent execution eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityAssessment {
    pub agent_eligible: bool,
    pub reason: &'static str,
}

impl CapabilityManifestV1 {
    /// Fail-closed agent eligibility check: ONLY valid v1 `agent-compatible` manifests pass.
    pub fn assess_agent_eligibility(manifest: Option<&Self>) -> CapabilityAssessment {
        let Some(manifest) = manifest else {
            return CapabilityAssessment {
                agent_eligible: false,
                reason: "missing-manifest",
            };
        };
        if manifest.version != CAPABILITY_MANIFEST_VERSION {
            return CapabilityAssessment {
                agent_eligible: false,
                reason: "invalid-manifest",
            };
        }
        match manifest.classification {
            CapabilityClassification::AgentCompatible => CapabilityAssessment {
                agent_eligible: true,
                reason: "eligible",
            },
            CapabilityClassification::TrustedLegacy => CapabilityAssessment {
                agent_eligible: false,
                reason: "trusted-legacy",
            },
            CapabilityClassification::DeniedToAgents => CapabilityAssessment {
                agent_eligible: false,
                reason: "denied-to-agents",
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WasiComponentLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_log_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_host_calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_executions: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WasiComponentArtifact {
    pub uri: String,
    pub digest: Sha256Digest,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WasiComponentWorld {
    pub package: String,
    pub world: String,
    pub version: String,
}

/// First-class manifest for a sandboxed WASI 0.2 Component Model node (`blok-runtime-wasm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasiComponentManifestV1 {
    pub version: String,
    pub artifact: WasiComponentArtifact,
    pub world: WasiComponentWorld,
    pub wasi_version: String,
    pub export_name: String,
    pub capability_manifest: CapabilityManifestV1,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<WasiComponentLimits>,
}
