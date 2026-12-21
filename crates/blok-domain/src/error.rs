//! Single canonical error model across all Blok layers (DRY: replaces 6 legacy error types).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Canonical error categories aligned 1:1 with `blok.runtime.v1.ErrorCategory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCategory {
    Validation,
    Configuration,
    Dependency,
    Timeout,
    Permission,
    RateLimit,
    NotFound,
    Conflict,
    Cancelled,
    Internal,
    Protocol,
    Data,
}

impl ErrorCategory {
    /// Single source of truth for default HTTP status codes by error category.
    pub const fn default_http_status(self) -> u16 {
        match self {
            Self::Validation => 400,
            Self::Permission => 403,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::Data => 422,
            Self::RateLimit => 429,
            Self::Cancelled => 499,
            Self::Configuration | Self::Internal => 500,
            Self::Dependency | Self::Protocol => 502,
            Self::Timeout => 504,
        }
    }

    /// Single source of truth for default retryability by error category.
    pub const fn default_retryable(self) -> bool {
        matches!(self, Self::Dependency | Self::Timeout | Self::RateLimit)
    }
}

/// Severity level aligned 1:1 with `blok.runtime.v1.ErrorSeverity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorSeverity {
    Info,
    Warn,
    #[default]
    Error,
    Fatal,
}

/// Optional extended diagnostic context boxed to keep `Result<T, BlokError>` compact on the happy path.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct BlokErrorExtra {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<BlokError>,
}

/// Canonical error carried across `blok-domain`, `blok-engine`, `blok-http`, gRPC, WASI, N-API, and `PyO3`.
#[derive(Debug, Clone, PartialEq, Error, Serialize, Deserialize)]
#[error("[{code}] ({node}): {message}")]
pub struct BlokError {
    pub code: String,
    pub message: String,
    pub node: String,
    pub category: ErrorCategory,
    pub severity: ErrorSeverity,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Box<BlokErrorExtra>>,
}

/// Kernel-reserved error codes defined by `PATTERN.md`.
pub const CODE_INVALID_INPUT: &str = "invalid_input";
pub const CODE_INVALID_OUTPUT: &str = "invalid_output";
pub const CODE_NOT_IMPLEMENTED: &str = "not_implemented";
pub const CODE_TIMEOUT: &str = "timeout";
pub const CODE_UNEXPECTED: &str = "unexpected";
pub const CODE_WORKFLOW_REF: &str = "workflow_ref";
pub const CODE_WORKFLOW_IF: &str = "workflow_if";
pub const CODE_WORKFLOW_EACH: &str = "workflow_each";
pub const CODE_WORKFLOW_NODE: &str = "workflow_node";
pub const CODE_UNAUTHENTICATED: &str = "unauthenticated";
pub const CODE_FORBIDDEN: &str = "forbidden";
pub const CODE_INVALID_SIGNATURE: &str = "invalid_signature";
pub const CODE_WORKFLOW_SUSPENDED: &str = "workflow_suspended";
pub const CODE_LEASE_LOST: &str = "lease_lost";
/// A request whose worker process died, hung or broke the protocol under it (ADR 0019). Retryable:
/// a fresh worker takes the next attempt.
pub const CODE_WORKER_LOST: &str = "worker_lost";
/// A step whose output, as the worker's response line, is over the worker protocol's line limit
/// (ADR 0019). Not retryable: the same input returns the same output again.
pub const CODE_OUTPUT_TOO_LARGE: &str = "output_too_large";
/// A step whose input, as the worker's request line, is over the worker protocol's line limit
/// (ADR 0019). Not retryable, and never sent to the worker.
pub const CODE_INPUT_TOO_LARGE: &str = "input_too_large";

impl BlokError {
    /// Constructs a canonical error with category-derived retryability.
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        node: impl Into<String>,
        category: ErrorCategory,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            node: node.into(),
            category,
            severity: ErrorSeverity::Error,
            retryable: category.default_retryable(),
            http_status: None,
            extra: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.extra.get_or_insert_with(Default::default).details = Some(details);
        self
    }

    pub fn with_remediation(mut self, remediation: impl Into<String>) -> Self {
        self.extra.get_or_insert_with(Default::default).remediation = Some(remediation.into());
        self
    }

    pub fn with_cause(mut self, cause: Self) -> Self {
        self.extra
            .get_or_insert_with(Default::default)
            .causes
            .push(cause);
        self
    }

    pub fn with_http_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn validation(
        code: impl Into<String>,
        message: impl Into<String>,
        node: impl Into<String>,
    ) -> Self {
        Self::new(code, message, node, ErrorCategory::Validation)
    }

    pub fn invalid_input(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::validation(CODE_INVALID_INPUT, message, node)
    }

    pub fn invalid_output(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(CODE_INVALID_OUTPUT, message, node, ErrorCategory::Internal)
    }

    pub fn not_implemented(node: impl Into<String>) -> Self {
        let node = node.into();
        Self::new(
            CODE_NOT_IMPLEMENTED,
            format!("{node} is not implemented yet."),
            node,
            ErrorCategory::Configuration,
        )
        .with_http_status(501)
    }

    pub fn timeout(node: impl Into<String>) -> Self {
        let node = node.into();
        Self::new(
            CODE_TIMEOUT,
            format!("{node} was aborted"),
            node,
            ErrorCategory::Timeout,
        )
    }

    pub fn unexpected(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(CODE_UNEXPECTED, message, node, ErrorCategory::Internal)
    }

    pub fn business(
        code: impl Into<String>,
        message: impl Into<String>,
        node: impl Into<String>,
    ) -> Self {
        Self::new(code, message, node, ErrorCategory::Data).with_retryable(false)
    }

    pub fn unauthenticated(node: impl Into<String>) -> Self {
        Self::new(
            CODE_UNAUTHENTICATED,
            "Authentication is required.",
            node,
            ErrorCategory::Permission,
        )
        .with_http_status(401)
    }

    pub fn forbidden(node: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(CODE_FORBIDDEN, message, node, ErrorCategory::Permission).with_http_status(403)
    }

    pub fn workflow_ref(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(CODE_WORKFLOW_REF, message, node, ErrorCategory::Internal)
    }

    pub fn workflow_if(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(CODE_WORKFLOW_IF, message, node, ErrorCategory::Internal)
    }

    pub fn workflow_each(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(CODE_WORKFLOW_EACH, message, node, ErrorCategory::Internal)
    }

    pub fn workflow_node(message: impl Into<String>, node: impl Into<String>) -> Self {
        Self::new(
            CODE_WORKFLOW_NODE,
            message,
            node,
            ErrorCategory::Configuration,
        )
    }

    /// Signals that a durable workflow suspended at a `wait` boundary (`202 Accepted`).
    pub fn suspended(
        run_id: impl Into<String>,
        wakeup_at_ms: Option<u64>,
        node: impl Into<String>,
    ) -> Self {
        let run_id = run_id.into();
        let details = serde_json::json!({
            "runId": run_id,
            "wakeupAtMs": wakeup_at_ms,
        });
        Self::new(
            CODE_WORKFLOW_SUSPENDED,
            format!("Workflow suspended for durable run \"{run_id}\"."),
            node,
            ErrorCategory::Conflict,
        )
        .with_retryable(false)
        .with_http_status(202)
        .with_details(details)
    }

    /// A durable run's write was refused: another execution holds the run now (ADR 0022).
    pub fn lease_lost(run_id: &str, node: impl Into<String>) -> Self {
        Self::new(
            CODE_LEASE_LOST,
            format!("Durable run \"{run_id}\" is held by another execution now."),
            node,
            ErrorCategory::Conflict,
        )
        .with_retryable(false)
    }

    /// True for the errors that end an execution without failing its run: a suspension, or a
    /// lost lease. No `onError`, undo or end write runs for them.
    pub fn stops_run(&self) -> bool {
        self.code == CODE_WORKFLOW_SUSPENDED || self.code == CODE_LEASE_LOST
    }

    /// True if this error may be retried when the node is marked idempotent (`PATTERN.md` step 7).
    /// Only `unexpected`, `timeout` and `worker_lost` are retried; business errors are answers,
    /// never retried.
    pub fn is_retryable_by_kernel(&self) -> bool {
        self.code == CODE_UNEXPECTED || self.code == CODE_TIMEOUT || self.code == CODE_WORKER_LOST
    }
}
