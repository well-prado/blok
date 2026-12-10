//! Generic `RuntimePlugin` adapter bridging ANY gRPC language sidecar into `RuntimeManager`.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, EnabledRuntimeConfig, RuntimePluginSpec, RuntimeTransport};
use blok_engine::{NodeHandler, RuntimePlugin};

use crate::client::{GrpcClientConfig, GrpcRuntimeClient};

/// Modular gRPC sidecar plugin usable for Python, Go, Rust, Node, Bun, Java, Ruby, PHP, or custom runtimes.
#[derive(Debug)]
pub struct GrpcSidecarPlugin {
    spec: RuntimePluginSpec,
    preconnected: Option<GrpcRuntimeClient>,
}

impl GrpcSidecarPlugin {
    /// Creates a lazy plugin that connects using `EnabledRuntimeConfig` (`endpoint` or `default_port`).
    pub fn new(spec: RuntimePluginSpec) -> Self {
        Self {
            spec,
            preconnected: None,
        }
    }

    /// Creates a plugin bound to an already-connected client (useful for custom TLS or duplex tests).
    pub fn with_client(spec: RuntimePluginSpec, client: GrpcRuntimeClient) -> Self {
        Self {
            spec,
            preconnected: Some(client),
        }
    }

    fn resolve_endpoint(&self, cfg: &EnabledRuntimeConfig) -> String {
        if let Some(ep) = &cfg.endpoint {
            return ep.clone();
        }
        let default_port = match &self.spec.transport {
            RuntimeTransport::GrpcSidecar { default_port, .. } => *default_port,
            _ => 9000,
        };
        let port = cfg.port.unwrap_or(default_port);
        format!("http://127.0.0.1:{port}")
    }
}

#[async_trait]
impl RuntimePlugin for GrpcSidecarPlugin {
    fn spec(&self) -> &RuntimePluginSpec {
        &self.spec
    }

    async fn load_handlers(
        &self,
        config: &EnabledRuntimeConfig,
    ) -> Result<Vec<Arc<dyn NodeHandler>>, BlokError> {
        let client = if let Some(existing) = &self.preconnected {
            existing.clone()
        } else {
            let endpoint = self.resolve_endpoint(config);
            GrpcRuntimeClient::connect(GrpcClientConfig::new(&self.spec.id, endpoint)).await?
        };
        client.discover_handlers().await
    }
}
