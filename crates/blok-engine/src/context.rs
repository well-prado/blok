//! Execution context handed to each node call (isolated per invocation, zero shared mutable globals).

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract, Principal};

use crate::ports::{Logger, SqlGateway};

/// Resolved credentials map scoped strictly to one step execution (`handle -> { field -> secret }`).
pub type ResolvedConnections = BTreeMap<String, BTreeMap<String, String>>;

/// Context passed into `NodeHandler::run`.
pub struct NodeContext {
    pub contract: NodeContract,
    pub log: Arc<dyn Logger>,
    pub connections: ResolvedConnections,
    pub run_id: Option<String>,
    /// The project database, only for nodes whose contract declares `effects: ["db"]` (ADR 0020).
    pub sql: Option<Arc<dyn SqlGateway>>,
}

impl std::fmt::Debug for NodeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Deliberately omit secret values from Debug output!
        let handles: Vec<&String> = self.connections.keys().collect();
        f.debug_struct("NodeContext")
            .field("node", &self.contract.id)
            .field("run_id", &self.run_id)
            .field("connection_handles", &handles)
            .field("sql", &self.sql.is_some())
            .finish_non_exhaustive()
    }
}

impl NodeContext {
    pub fn new(contract: NodeContract, log: Arc<dyn Logger>) -> Self {
        Self {
            contract,
            log,
            connections: BTreeMap::new(),
            run_id: None,
            sql: None,
        }
    }

    /// Produces a business error if `code` is declared in this node's contract;
    /// otherwise returns an `unexpected` bug error (`PATTERN.md` step 3).
    pub fn fail(&self, code: &str, message: impl Into<String>) -> BlokError {
        if !self.contract.declares_error(code) {
            return BlokError::unexpected(
                format!(
                    "{} failed with \"{code}\", which its contract does not declare.",
                    self.contract.id
                ),
                &self.contract.id,
            );
        }
        BlokError::business(code, message, &self.contract.id)
    }

    /// Reads a resolved managed connection field (e.g. `ctx.connection("stripe", "apiKey")`).
    pub fn connection(&self, handle: &str, field: &str) -> Option<&str> {
        self.connections
            .get(handle)
            .and_then(|fields| fields.get(field))
            .map(String::as_str)
    }
}

/// Optional call metadata passed across workflow-to-step invocations.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub parent: Option<String>,
    pub key: Option<String>,
    pub run_id: Option<String>,
    pub step_key_prefix: Option<String>,
    pub idempotency_key: Option<String>,
    pub runtime_kind: Option<String>,
    pub connect: BTreeMap<String, String>,
    pub auth: Option<Principal>,
}
