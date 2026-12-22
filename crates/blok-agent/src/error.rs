//! The agent's error type.

/// Everything that can go wrong in the agent. Each variant names the part that failed.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// A config older than the ledger's: refused, the old one keeps serving.
    #[error("refused generation {offered}: the ledger holds generation {current}")]
    Stale { offered: u64, current: u64 },
    #[error("control plane: {0}")]
    Control(String),
    /// The control plane gave no answer, or a gateway or its own failure (5xx) answered.
    #[error("control plane: {0}")]
    Unreachable(String),
    #[error("runtime: {0}")]
    Runtime(String),
    #[error("edge: {0}")]
    Edge(String),
    #[error("mesh: {0}")]
    Mesh(String),
    #[error("tls: {0}")]
    Tls(String),
    #[error("{0}")]
    Invalid(String),
}

/// `Result` with [`AgentError`].
pub type Result<T> = std::result::Result<T, AgentError>;
