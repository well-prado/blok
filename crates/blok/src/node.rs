//! In-process nodes and Rust workflows, and how an engine loads them.
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::shape::Shape;

/// A node written in Rust (`#[node]`): it runs inside the engine's process, with no worker.
pub trait Node: Copy + Send + Sync + 'static {
    const ID: &'static str;
    type Input: Shape + DeserializeOwned + Send;
    type Output: Shape + Serialize + Send;
    fn contract() -> NodeContract;
    fn run(
        input: Self::Input,
        ctx: &NodeContext,
    ) -> impl Future<Output = Result<Self::Output, NodeError>> + Send;
}

/// A workflow written in Rust (`#[workflow]`): its definition is the graph the engine runs.
pub trait Workflow: Copy {
    const ID: &'static str;
    fn definition() -> Result<blok_domain::Workflow, BlokError>;
}

/// A node's error. Business errors are declared in `#[node(errors = [..])]`.
#[derive(Debug, Clone)]
pub struct NodeError(pub BlokError);

impl NodeError {
    /// A business error: the run fails with `code`, and retrying would not help.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self(BlokError::business(code, message, ""))
    }

    /// A passing failure (a service is down): the durable run retries with backoff.
    pub fn retryable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self(BlokError::new(code, message, "", ErrorCategory::Dependency).with_retryable(true))
    }
}

impl From<BlokError> for NodeError {
    fn from(error: BlokError) -> Self {
        Self(error)
    }
}

#[derive(Debug)]
struct Handler<N> {
    contract: NodeContract,
    node: PhantomData<N>,
}

#[async_trait]
impl<N: Node + std::fmt::Debug> NodeHandler for Handler<N> {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let input = serde_json::from_value(input)
            .map_err(|e| BlokError::invalid_input(e.to_string(), N::ID))?;
        let output = N::run(input, ctx).await.map_err(|NodeError(mut error)| {
            if error.node.is_empty() {
                N::ID.clone_into(&mut error.node);
            }
            error
        })?;
        serde_json::to_value(output).map_err(|e| BlokError::unexpected(e.to_string(), N::ID))
    }
}

/// Loads Rust nodes and workflows into an engine:
/// `EngineBuilder::new().add_node(create_order).add_workflow(checkout)?.build()`.
pub trait Register: Sized {
    fn add_node<N: Node + std::fmt::Debug>(self, node: N) -> Self;
    fn add_workflow<W: Workflow>(self, workflow: W) -> Result<Self, BlokError>;
}

impl Register for EngineBuilder {
    fn add_node<N: Node + std::fmt::Debug>(self, _node: N) -> Self {
        self.node(Arc::new(Handler::<N> {
            contract: N::contract(),
            node: PhantomData,
        }))
    }

    fn add_workflow<W: Workflow>(self, _workflow: W) -> Result<Self, BlokError> {
        Ok(self.workflow(W::ID, W::definition()?))
    }
}
