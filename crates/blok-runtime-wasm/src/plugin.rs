//! `RuntimePlugin` adapter registering `runtime.wasi` into `blok_engine::RuntimeManager`.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, EnabledRuntimeConfig, RUNTIME_WASI, RuntimePluginSpec, RuntimeTransport,
};
use blok_engine::{NodeHandler, RuntimePlugin};

use crate::handler::WasiNodeHandler;

/// Modular WASI 0.2 runtime plugin requiring zero external language toolchains on the host.
#[derive(Debug)]
pub struct WasiRuntimePlugin {
    spec: RuntimePluginSpec,
    handlers: Vec<Arc<WasiNodeHandler>>,
}

impl Default for WasiRuntimePlugin {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl WasiRuntimePlugin {
    pub fn new(handlers: Vec<Arc<WasiNodeHandler>>) -> Self {
        Self {
            spec: RuntimePluginSpec {
                id: RUNTIME_WASI.to_owned(),
                display_name: "WASI 0.2 Sandbox".to_owned(),
                description:
                    "Embedded Wasmtime WASI 0.2 Component Model sandbox (zero host toolchain required)."
                        .to_owned(),
                transport: RuntimeTransport::WasiComponent,
                host_requirements: vec![],
                aliases: vec![],
                default_enabled: true,
            },
            handlers,
        }
    }

    pub fn with_handler(mut self, handler: Arc<WasiNodeHandler>) -> Self {
        self.handlers.push(handler);
        self
    }
}

#[async_trait]
impl RuntimePlugin for WasiRuntimePlugin {
    fn spec(&self) -> &RuntimePluginSpec {
        &self.spec
    }

    async fn load_handlers(
        &self,
        _config: &EnabledRuntimeConfig,
    ) -> Result<Vec<Arc<dyn NodeHandler>>, BlokError> {
        Ok(self
            .handlers
            .iter()
            .map(|h| Arc::clone(h) as Arc<dyn NodeHandler>)
            .collect())
    }
}
