//! Benchmark worker for the cross-core benchmark (benchmarks/cores/SPEC.md).
//!
//! Serves one node, `echo`: input {value} -> output {value}. Built against this
//! repo's own Rust SDK (path dependency on sdks/rust) and started the way the
//! SDK's own `src/main.rs` starts its gRPC transport: `ServerConfig::from_env()`
//! then `grpc_server::serve_grpc_on`. Environment, as `blokctl dev` sets it:
//!
//!     BLOK_TRANSPORT=grpc GRPC_PORT=50103 GRPC_HOST=127.0.0.1 ./echo-worker

use std::sync::Arc;

use async_trait::async_trait;
use blok::blok_error::BlokError;
use blok::config::ServerConfig;
use blok::grpc_server::serve_grpc_on;
use blok::node::TypedNode;
use blok::registry::NodeRegistry;
use blok::types::Context;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing_subscriber::EnvFilter;

/// Both the input and the output of the echo node.
#[derive(Deserialize, Serialize, JsonSchema)]
struct EchoIO {
    value: String,
}

struct EchoNode;

#[async_trait]
impl TypedNode for EchoNode {
    type Input = EchoIO;
    type Output = EchoIO;

    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Returns its input unchanged (benchmark node)"
    }

    async fn run(&self, _ctx: &mut Context, input: EchoIO) -> Result<EchoIO, BlokError> {
        Ok(EchoIO { value: input.value })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let config = ServerConfig::from_env();
    if !config.enable_grpc {
        return Err("echo worker serves gRPC only: set BLOK_TRANSPORT=grpc".into());
    }

    let mut registry = NodeRegistry::new(&config.version);
    registry.register_typed(EchoNode);

    serve_grpc_on(
        Arc::new(Mutex::new(registry)),
        &config.grpc_host,
        config.grpc_port,
        config.version.clone(),
        config.grpc_max_message_bytes,
    )
    .await
}
