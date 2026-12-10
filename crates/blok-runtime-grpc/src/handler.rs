//! `NodeHandler` adapter bridging a remote gRPC SDK node into `blok-engine` (OCP + LSP).

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use blok_engine::{NodeContext, NodeHandler};
use serde_json::Value;

use crate::client::GrpcRuntimeClient;

/// Executes a remote language SDK node via gRPC as a first-class `blok_engine::NodeHandler`.
#[derive(Debug, Clone)]
pub struct GrpcNodeHandler {
    contract: NodeContract,
    client: GrpcRuntimeClient,
}

impl GrpcNodeHandler {
    pub fn new(contract: NodeContract, client: GrpcRuntimeClient) -> Self {
        Self { contract, client }
    }
}

#[async_trait]
impl NodeHandler for GrpcNodeHandler {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let run_id = ctx.run_id.as_deref().unwrap_or("");
        self.client
            .execute(&self.contract.id, &input, run_id, self.contract.timeout_ms)
            .await
    }
}
