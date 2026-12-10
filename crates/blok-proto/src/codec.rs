//! Canonical conversions between `blok-domain` types and `blok.runtime.v1` protobuf messages.
//!
//! Single source of truth reused by `blok-runtime-grpc`, `blok-server`, and `sdks/rust`.

use blok_domain::{
    BlokError, CapabilityManifestV1, ErrorCategory, ErrorSeverity, JsonSchema, NodeContract,
};
use serde_json::Value;

use crate::v1;

impl From<ErrorCategory> for v1::ErrorCategory {
    fn from(cat: ErrorCategory) -> Self {
        match cat {
            ErrorCategory::Validation => Self::Validation,
            ErrorCategory::Configuration => Self::Configuration,
            ErrorCategory::Dependency => Self::Dependency,
            ErrorCategory::Timeout => Self::Timeout,
            ErrorCategory::Permission => Self::Permission,
            ErrorCategory::RateLimit => Self::RateLimit,
            ErrorCategory::NotFound => Self::NotFound,
            ErrorCategory::Conflict => Self::Conflict,
            ErrorCategory::Cancelled => Self::Cancelled,
            ErrorCategory::Internal => Self::Internal,
            ErrorCategory::Protocol => Self::Protocol,
            ErrorCategory::Data => Self::Data,
        }
    }
}

impl From<v1::ErrorCategory> for ErrorCategory {
    fn from(cat: v1::ErrorCategory) -> Self {
        match cat {
            v1::ErrorCategory::Validation => Self::Validation,
            v1::ErrorCategory::Configuration => Self::Configuration,
            v1::ErrorCategory::Dependency => Self::Dependency,
            v1::ErrorCategory::Timeout => Self::Timeout,
            v1::ErrorCategory::Permission => Self::Permission,
            v1::ErrorCategory::RateLimit => Self::RateLimit,
            v1::ErrorCategory::NotFound => Self::NotFound,
            v1::ErrorCategory::Conflict => Self::Conflict,
            v1::ErrorCategory::Cancelled => Self::Cancelled,
            v1::ErrorCategory::Protocol => Self::Protocol,
            v1::ErrorCategory::Data => Self::Data,
            v1::ErrorCategory::CategoryUnspecified | v1::ErrorCategory::Internal => Self::Internal,
        }
    }
}

impl From<ErrorSeverity> for v1::ErrorSeverity {
    fn from(sev: ErrorSeverity) -> Self {
        match sev {
            ErrorSeverity::Info => Self::Info,
            ErrorSeverity::Warn => Self::Warn,
            ErrorSeverity::Error => Self::Error,
            ErrorSeverity::Fatal => Self::Fatal,
        }
    }
}

impl From<v1::ErrorSeverity> for ErrorSeverity {
    fn from(sev: v1::ErrorSeverity) -> Self {
        match sev {
            v1::ErrorSeverity::Info => Self::Info,
            v1::ErrorSeverity::Warn => Self::Warn,
            v1::ErrorSeverity::Fatal => Self::Fatal,
            v1::ErrorSeverity::SeverityUnspecified | v1::ErrorSeverity::Error => Self::Error,
        }
    }
}

/// Converts a canonical `BlokError` into a wire `blok.runtime.v1.NodeError`.
pub fn blok_error_to_proto(err: &BlokError, runtime_kind: &str) -> v1::NodeError {
    let category: v1::ErrorCategory = err.category.into();
    let severity: v1::ErrorSeverity = err.severity.into();
    let (remediation, details_json, causes) = if let Some(extra) = &err.extra {
        let details = extra
            .details
            .as_ref()
            .and_then(|v| serde_json::to_vec(v).ok())
            .unwrap_or_default();
        let nested = extra
            .causes
            .iter()
            .map(|c| blok_error_to_proto(c, runtime_kind))
            .collect();
        (
            extra.remediation.clone().unwrap_or_default(),
            details,
            nested,
        )
    } else {
        (String::new(), Vec::new(), Vec::new())
    };

    v1::NodeError {
        code: err.code.clone(),
        category: i32::from(category),
        severity: i32::from(severity),
        node: err.node.clone(),
        sdk: "blok-rust-core".to_owned(),
        sdk_version: env!("CARGO_PKG_VERSION").to_owned(),
        runtime_kind: runtime_kind.to_owned(),
        at: None,
        message: err.message.clone(),
        description: String::new(),
        remediation,
        doc_url: String::new(),
        causes,
        stack: String::new(),
        context_snapshot_json: Vec::new(),
        http_status: i32::from(
            err.http_status
                .unwrap_or_else(|| err.category.default_http_status()),
        ),
        retryable: err.retryable,
        retry_after_ms: 0,
        details_json,
    }
}

/// Converts a wire `blok.runtime.v1.NodeError` into a canonical `BlokError`.
pub fn blok_error_from_proto(proto: &v1::NodeError, fallback_node: &str) -> BlokError {
    let category = v1::ErrorCategory::try_from(proto.category)
        .map_or(ErrorCategory::Internal, ErrorCategory::from);
    let severity = v1::ErrorSeverity::try_from(proto.severity)
        .map_or(ErrorSeverity::Error, ErrorSeverity::from);

    let node = if proto.node.is_empty() {
        fallback_node.to_owned()
    } else {
        proto.node.clone()
    };
    let code = if proto.code.is_empty() {
        "unexpected".to_owned()
    } else {
        proto.code.clone()
    };

    let mut err =
        BlokError::new(code, &proto.message, node, category).with_retryable(proto.retryable);
    err.severity = severity;
    if let Ok(status) = u16::try_from(proto.http_status)
        && (100..=599).contains(&status)
    {
        err.http_status = Some(status);
    }
    if !proto.remediation.is_empty() {
        err = err.with_remediation(&proto.remediation);
    }
    if !proto.details_json.is_empty()
        && let Ok(val) = serde_json::from_slice::<Value>(&proto.details_json)
    {
        err = err.with_details(val);
    }
    for cause in &proto.causes {
        err = err.with_cause(blok_error_from_proto(cause, fallback_node));
    }
    err
}

/// Reflects a gRPC `NodeDescriptor` into a canonical `NodeContract`.
pub fn contract_from_descriptor(desc: &v1::NodeDescriptor) -> NodeContract {
    let input = parse_schema_bytes(&desc.input_schema_json);
    let output = parse_schema_bytes(&desc.output_schema_json);
    let mut contract = NodeContract::new(&desc.name, input, output);
    contract.description.clone_from(&desc.description);
    if !desc.capability_manifest_json.is_empty()
        && let Ok(manifest) =
            serde_json::from_slice::<CapabilityManifestV1>(&desc.capability_manifest_json)
    {
        contract.capability_manifest = Some(manifest);
    }
    contract
}

/// Serializes a canonical `NodeContract` into a gRPC `NodeDescriptor`.
pub fn descriptor_from_contract(contract: &NodeContract) -> v1::NodeDescriptor {
    v1::NodeDescriptor {
        name: contract.id.clone(),
        description: contract.description.clone(),
        input_schema_json: serde_json::to_vec(&contract.input).unwrap_or_default(),
        output_schema_json: serde_json::to_vec(&contract.output).unwrap_or_default(),
        tags: Vec::new(),
        capability_manifest_json: contract
            .capability_manifest
            .as_ref()
            .and_then(|m| serde_json::to_vec(m).ok())
            .unwrap_or_default(),
    }
}

fn parse_schema_bytes(bytes: &[u8]) -> JsonSchema {
    if bytes.is_empty() {
        return JsonSchema::any();
    }
    serde_json::from_slice::<JsonSchema>(bytes).unwrap_or_else(|_| JsonSchema::any())
}
