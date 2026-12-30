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
    /// How many attempts the failed step's own `retries` allows its run; never on the wire.
    #[serde(skip)]
    pub attempts: Option<u32>,
    /// It came from a step or a workflow with `neverStore`: its text is only for the caller.
    #[serde(skip)]
    pub private: bool,
    /// A step with `neverStore` that had read before in its run failed to read again.
    #[serde(skip)]
    pub reread: bool,
}

/// Said where the text of such an error would be stored or logged.
pub const NEVER_STORED_TEXT: &str = "The text of this error is not stored (\"neverStore\").";

/// Canonical error carried across `blok-domain`, `blok-engine`, `blok-http`, gRPC, WASI, N-API, and `PyO3`.
#[derive(Debug, Clone, PartialEq, Error, Serialize, Deserialize)]
#[error("[{code}] ({node}): {}", self.told())]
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

/// The details key of [`BlokError::with_retry_after_ms`].
pub const RETRY_AFTER_MS: &str = "retryAfterMs";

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
/// Somebody trying a workflow out asked it to stop there, or it may not go on (BLOK-444).
pub const CODE_TRY_STOPPED: &str = "try_stopped";
/// A run that goes on needs what a step with `neverStore` had returned to it, and that is gone.
pub const CODE_OUTPUT_NOT_KEPT: &str = "output_not_kept";
/// What an error of the run itself names as its node.
const RUN_NODE: &str = "engine";
/// A run that a person or another run stopped (BLOK-416): the error its next step fails with.
pub const CODE_RUN_CANCELLED: &str = "run_cancelled";
/// A run past its workflow's `timeout` (BLOK-421): the error its next step fails with.
pub const CODE_RUN_TIMEOUT: &str = "run_timeout";
/// A request whose worker process died, hung or broke the protocol under it (ADR 0019). Retryable:
/// a fresh worker takes the next attempt.
pub const CODE_WORKER_LOST: &str = "worker_lost";
/// What a step fails with when a connected account (blok.json `connections.accounts`) gives no
/// token: nobody signed in, the consent ended, the provider refused, or it is away. Their messages
/// are for whoever runs the app, not for its callers.
pub const ACCOUNT_CODES: [&str; 4] = [
    "account_not_connected",
    "account_needs_reconnect",
    "account_refused",
    "account_unavailable",
];
/// What an error of the app's connections names as its node.
pub const CONNECTIONS_NODE: &str = "cli.connections";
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

    /// How long the receiver asked to wait before the next try (a 429's `Retry-After`, a spent
    /// budget's window): kept as `retryAfterMs` in the details, beside what they already hold. A
    /// durable run does not try again before it (BLOK-262).
    #[must_use]
    pub fn with_retry_after_ms(mut self, wait_ms: u64) -> Self {
        let extra = self.extra.get_or_insert_with(Default::default);
        let wait = Value::from(wait_ms);
        match &mut extra.details {
            Some(Value::Object(map)) => {
                map.insert(RETRY_AFTER_MS.to_owned(), wait);
            }
            // Details that are not an object stay as they are: the wait is advice, not the error.
            Some(_) => {}
            none @ None => {
                let mut map = serde_json::Map::new();
                map.insert(RETRY_AFTER_MS.to_owned(), wait);
                *none = Some(Value::Object(map));
            }
        }
        self
    }

    /// The wait [`Self::with_retry_after_ms`] recorded, if any.
    #[must_use]
    pub fn retry_after_ms(&self) -> Option<u64> {
        let details = self.extra.as_ref()?.details.as_ref()?;
        details.get(RETRY_AFTER_MS)?.as_u64()
    }

    /// Marks the error of a step or a workflow with `neverStore` (ADR 0083): whoever stores or logs
    /// it shows its code and node ([`Self::told`], `Display`), and its caller still gets it whole.
    /// One the run itself raises says nothing of its values and stays as it is.
    #[must_use]
    pub fn into_private(mut self) -> Self {
        if self.node == RUN_NODE {
            return self;
        }
        self.extra.get_or_insert_with(Default::default).private = true;
        self
    }

    /// Marks the failure of a step with `neverStore` to read again what it had read in its run: no
    /// `catch` takes it, as the first time it did not fail (ADR 0083).
    #[must_use]
    pub fn into_reread(mut self) -> Self {
        self.extra.get_or_insert_with(Default::default).reread = true;
        self
    }

    #[must_use]
    pub fn is_reread(&self) -> bool {
        self.extra.as_ref().is_some_and(|extra| extra.reread)
    }

    #[must_use]
    pub fn is_private(&self) -> bool {
        self.extra.as_ref().is_some_and(|extra| extra.private)
    }

    /// Its message, as it may be stored and logged.
    #[must_use]
    pub fn told(&self) -> &str {
        if self.is_private() {
            NEVER_STORED_TEXT
        } else {
            &self.message
        }
    }

    /// The error as it may be stored: a private one without its text, details and causes, but for
    /// how long to wait before the next try.
    #[must_use]
    pub fn to_store(&self) -> Self {
        if !self.is_private() {
            return self.clone();
        }
        let mut stored = Self {
            message: NEVER_STORED_TEXT.to_owned(),
            extra: None,
            ..self.clone()
        };
        if let Some(wait) = self.retry_after_ms() {
            stored = stored.with_retry_after_ms(wait);
        }
        stored
    }

    /// Lets the run make `attempts` attempts on this error: a step's own `retries` (BLOK-377). A
    /// step around it (a sub-workflow's) lowers it.
    #[must_use]
    pub fn with_attempts(mut self, attempts: u32) -> Self {
        let extra = self.extra.get_or_insert_with(Default::default);
        extra.attempts = Some(extra.attempts.map_or(attempts, |own| own.min(attempts)));
        self
    }

    /// The attempts [`Self::with_attempts`] allows, if a step said so.
    #[must_use]
    pub fn attempts(&self) -> Option<u32> {
        self.extra.as_ref()?.attempts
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

    /// Whether BLOK had no token of a connected account to give, and not a node of the app whose
    /// own error has one of these names.
    pub fn is_account_trouble(&self) -> bool {
        self.node == CONNECTIONS_NODE && ACCOUNT_CODES.contains(&self.code.as_str())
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

    /// The run was stopped (BLOK-416): it starts no more steps, undoes the finished ones and ends
    /// `cancelled`. Who asked and why are on the run, not in this text, which its caller reads.
    pub fn run_cancelled(run_id: &str) -> Self {
        Self::new(
            CODE_RUN_CANCELLED,
            format!("Durable run \"{run_id}\" was cancelled."),
            RUN_NODE,
            ErrorCategory::Conflict,
        )
        .with_retryable(false)
    }

    /// The run went past its workflow's `timeout` (BLOK-421): it starts no more steps, undoes the
    /// finished ones and fails. `after` names the error it would have tried again after.
    pub fn run_timeout(run: Option<&str>, after: Option<&Self>) -> Self {
        let run = run.map_or_else(|| "The run".to_owned(), |id| format!("Run \"{id}\""));
        let last = after.map_or_else(String::new, |err| {
            format!(" It had failed with \"{}\": {}", err.code, err.told())
        });
        Self::new(
            CODE_RUN_TIMEOUT,
            format!("{run} took longer than its workflow's \"timeout\".{last}"),
            RUN_NODE,
            ErrorCategory::Timeout,
        )
        .with_retryable(false)
    }

    /// Whether the run itself ran out of time, not a node or a `fail` that names its error so.
    pub fn times_run_out(&self) -> bool {
        self.code == CODE_RUN_TIMEOUT && self.node == RUN_NODE
    }

    /// Whether the run itself lost a value it needs (ADR 0083), not a node or a `fail` that names its
    /// error the same. Nothing takes this one as data: the run would go on without what it left out.
    #[must_use]
    pub fn lost_a_value(&self) -> bool {
        self.code == CODE_OUTPUT_NOT_KEPT && self.node == RUN_NODE
    }

    /// Whether the run itself was stopped, not a node or a `fail` that names its error the same.
    pub fn cancels_run(&self) -> bool {
        self.code == CODE_RUN_CANCELLED && self.node == RUN_NODE
    }

    /// True for the errors that end an execution without failing its run: a suspension, a lost
    /// lease, or a try that stops where it was asked to. No `onError`, undo or end write runs for them.
    pub fn stops_run(&self) -> bool {
        [CODE_WORKFLOW_SUSPENDED, CODE_LEASE_LOST, CODE_TRY_STOPPED].contains(&self.code.as_str())
    }

    /// True if this error may be retried when the node is marked idempotent (`PATTERN.md` step 7).
    /// Only `unexpected`, `timeout` and `worker_lost` are retried; business errors are answers,
    /// never retried.
    pub fn is_retryable_by_kernel(&self) -> bool {
        self.code == CODE_UNEXPECTED || self.code == CODE_TIMEOUT || self.code == CODE_WORKER_LOST
    }
}
