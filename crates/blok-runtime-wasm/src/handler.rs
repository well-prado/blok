//! `NodeHandler` adapter bridging a WASI 0.2 Component into `blok-engine` (OCP + LSP).

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, WasiComponentManifestV1};
use blok_engine::{NodeContext, NodeHandler};
use serde_json::Value;

use crate::host::WasmHost;

/// Executes a sandboxed WASI 0.2 Component as a first-class `blok_engine::NodeHandler`.
pub struct WasiNodeHandler {
    contract: NodeContract,
    manifest: WasiComponentManifestV1,
    wasm_bytes: Arc<[u8]>,
    host: Arc<WasmHost>,
}

impl std::fmt::Debug for WasiNodeHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasiNodeHandler")
            .field("id", &self.contract.id)
            .field("digest", &self.manifest.artifact.digest)
            .finish_non_exhaustive()
    }
}

impl WasiNodeHandler {
    pub fn new(
        mut contract: NodeContract,
        manifest: WasiComponentManifestV1,
        wasm_bytes: impl Into<Arc<[u8]>>,
        host: Arc<WasmHost>,
    ) -> Self {
        contract.capability_manifest = Some(manifest.capability_manifest.clone());
        Self {
            contract,
            manifest,
            wasm_bytes: wasm_bytes.into(),
            host,
        }
    }
}

#[async_trait]
impl NodeHandler for WasiNodeHandler {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let res = self
            .host
            .execute(
                &self.contract.id,
                &self.manifest,
                &self.wasm_bytes,
                &input,
                ctx.connections.clone(),
                Arc::clone(&ctx.log),
            )
            .await;

        match res {
            Ok(val) => Ok(val),
            Err(err) => {
                // Enforce `PATTERN.md` step 3: undeclared business error codes become `unexpected`.
                if err.category == blok_domain::ErrorCategory::Data
                    && !self.contract.declares_error(&err.code)
                {
                    return Err(ctx.fail(&err.code, err.message));
                }
                Err(err)
            }
        }
    }
}
