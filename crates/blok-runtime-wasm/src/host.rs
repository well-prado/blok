//! Long-lived Wasmtime Component Model host with SHA-256 compilation cache, fuel, and epoch interruption.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use blok_domain::{BlokError, ErrorCategory, Sha256Digest, WasiComponentManifestV1};
use blok_engine::{Logger, ResolvedConnections};
use serde::Deserialize;
use serde_json::Value;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine as WasmEngine, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::limits::{EffectiveLimits, WasmHostConfig, verify_capabilities, verify_digest};

#[allow(
    clippy::all,
    clippy::pedantic,
    missing_debug_implementations,
    unreachable_pub
)]
mod bindings {
    wasmtime::component::bindgen!({
        world: "blok-node",
        path: "wit/blok-node.wit",
        imports: { default: async },
        exports: { default: async },
    });
}

use bindings::BlokNode;
use bindings::blok::runtime::host::Host as BlokHostInterface;

struct CachedComponent {
    component: Component,
    last_used: Instant,
}

/// Runtime cache telemetry for diagnostics and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmHostStats {
    pub cached_components: usize,
}

const EPOCH_TICK_MS: u64 = 10;

/// Long-lived Wasmtime Component Model host shared across all WASI nodes in the engine.
pub struct WasmHost {
    engine: WasmEngine,
    linker: Linker<GuestState>,
    config: WasmHostConfig,
    cache: Mutex<BTreeMap<String, CachedComponent>>,
    epoch_stop: Arc<AtomicBool>,
}

impl Drop for WasmHost {
    fn drop(&mut self) {
        self.epoch_stop.store(true, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for WasmHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmHost")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

struct GuestState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    connections: ResolvedConnections,
    log: Arc<dyn Logger>,
    max_host_calls: u32,
    host_calls: u32,
    max_log_bytes: usize,
    log_bytes: usize,
}

impl WasiView for GuestState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl BlokHostInterface for GuestState {
    fn get_connection(
        &mut self,
        handle: String,
        field: String,
    ) -> impl std::future::Future<Output = Option<String>> + Send {
        if self.host_calls >= self.max_host_calls {
            return std::future::ready(None);
        }
        self.host_calls += 1;
        let value = self
            .connections
            .get(&handle)
            .and_then(|fields| fields.get(&field))
            .cloned();
        std::future::ready(value)
    }

    fn log(
        &mut self,
        level: String,
        message: String,
    ) -> impl std::future::Future<Output = ()> + Send {
        if self.host_calls >= self.max_host_calls {
            return std::future::ready(());
        }
        self.host_calls += 1;
        if self.log_bytes.saturating_add(message.len()) > self.max_log_bytes {
            return std::future::ready(());
        }
        self.log_bytes += message.len();
        if level.eq_ignore_ascii_case("error") {
            self.log.error(&message);
        } else {
            self.log.info(&message);
        }
        std::future::ready(())
    }
}

#[derive(Deserialize)]
struct GuestErrorPayload {
    code: String,
    message: String,
}

impl WasmHost {
    /// Creates a new long-lived Wasmtime host with fuel, epoch interruption, and WASI 0.2 bindings.
    pub fn new(config: WasmHostConfig) -> Result<Self, BlokError> {
        let mut engine_cfg = Config::new();
        engine_cfg.wasm_component_model(true);
        engine_cfg.consume_fuel(true);
        engine_cfg.epoch_interruption(true);

        let engine = WasmEngine::new(&engine_cfg).map_err(|err| {
            BlokError::new(
                "wasi_host_init_failed",
                format!("Failed to initialize Wasmtime engine: {err}"),
                "runtime.wasi",
                ErrorCategory::Configuration,
            )
        })?;

        let mut linker = Linker::<GuestState>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker).map_err(|err| {
            BlokError::new(
                "wasi_host_init_failed",
                format!("Failed to register WASI 0.2 host interfaces: {err}"),
                "runtime.wasi",
                ErrorCategory::Configuration,
            )
        })?;
        BlokNode::add_to_linker::<_, HasSelf<_>>(&mut linker, |state: &mut GuestState| state)
            .map_err(|err| {
                BlokError::new(
                    "wasi_host_init_failed",
                    format!("Failed to register blok:runtime/host interface: {err}"),
                    "runtime.wasi",
                    ErrorCategory::Configuration,
                )
            })?;

        let epoch_stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&epoch_stop);
        let ticker_engine = engine.clone();
        let _ = std::thread::Builder::new()
            .name("blok-wasi-epoch".to_owned())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                    ticker_engine.increment_epoch();
                }
            });

        Ok(Self {
            engine,
            linker,
            config,
            cache: Mutex::new(BTreeMap::new()),
            epoch_stop,
        })
    }

    pub fn stats(&self) -> WasmHostStats {
        let count = self.cache.lock().map_or(0, |guard| guard.len());
        WasmHostStats {
            cached_components: count,
        }
    }

    /// Compiles (or retrieves from SHA-256 cache) and executes a WASI Component Model node.
    pub async fn execute(
        &self,
        node_id: &str,
        manifest: &WasiComponentManifestV1,
        wasm_bytes: &[u8],
        input: &Value,
        connections: ResolvedConnections,
        log: Arc<dyn Logger>,
    ) -> Result<Value, BlokError> {
        verify_capabilities(manifest, &self.config.approved_capabilities, node_id)?;

        let limits = self.config.resolve_limits(manifest.limits.as_ref());
        let input_json = serde_json::to_string(input)
            .map_err(|err| BlokError::invalid_input(err.to_string(), node_id))?;
        if input_json.len() > limits.max_input_bytes {
            return Err(BlokError::invalid_input(
                format!(
                    "Input payload ({} bytes) exceeds WASI limit ({} bytes).",
                    input_json.len(),
                    limits.max_input_bytes
                ),
                node_id,
            ));
        }

        let component = self
            .get_or_compile(&manifest.artifact.digest, wasm_bytes, node_id)
            .await?;
        let raw_output = self
            .run_component(node_id, &component, input_json, limits, connections, log)
            .await?;

        if raw_output.len() > limits.max_output_bytes {
            return Err(BlokError::invalid_output(
                format!(
                    "Output payload ({} bytes) exceeds WASI limit ({} bytes).",
                    raw_output.len(),
                    limits.max_output_bytes
                ),
                node_id,
            ));
        }
        serde_json::from_str::<Value>(&raw_output).map_err(|err| {
            BlokError::invalid_output(
                format!("WASI component returned invalid JSON: {err}"),
                node_id,
            )
        })
    }

    /// The bytes are checked against the digest only when they are compiled: a cached component
    /// was compiled from bytes that matched it, so a call never hashes the component again.
    async fn get_or_compile(
        &self,
        digest: &Sha256Digest,
        wasm_bytes: &[u8],
        node_id: &str,
    ) -> Result<Component, BlokError> {
        if let Ok(mut guard) = self.cache.lock()
            && let Some(entry) = guard.get_mut(digest.as_str())
        {
            entry.last_used = Instant::now();
            return Ok(entry.component.clone());
        }
        verify_digest(wasm_bytes, digest, node_id)?;

        let engine = self.engine.clone();
        let owned_bytes = wasm_bytes.to_vec();
        let owned_id = node_id.to_owned();
        let compiled = tokio::task::spawn_blocking(move || Component::new(&engine, &owned_bytes))
            .await
            .map_err(|err| {
                BlokError::unexpected(
                    format!("WASI compile task failed for \"{owned_id}\": {err}"),
                    node_id,
                )
            })?
            .map_err(|err| {
                BlokError::new(
                    "wasi_compile_failed",
                    format!("Failed to compile WASI component \"{node_id}\": {err}"),
                    node_id,
                    ErrorCategory::Configuration,
                )
            })?;

        if self.config.max_cached_components > 0
            && let Ok(mut guard) = self.cache.lock()
        {
            if guard.len() >= self.config.max_cached_components
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
            guard.insert(
                digest.as_str().to_owned(),
                CachedComponent {
                    component: compiled.clone(),
                    last_used: Instant::now(),
                },
            );
        }
        Ok(compiled)
    }

    async fn run_component(
        &self,
        node_id: &str,
        component: &Component,
        input_json: String,
        limits: EffectiveLimits,
        connections: ResolvedConnections,
        log: Arc<dyn Logger>,
    ) -> Result<String, BlokError> {
        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.max_memory_bytes)
            .table_elements(10_000)
            .instances(10)
            .tables(10)
            .memories(4)
            .build();
        let state = GuestState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            limits: store_limits,
            connections,
            log,
            max_host_calls: limits.max_host_calls,
            host_calls: 0,
            max_log_bytes: limits.max_log_bytes,
            log_bytes: 0,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(limits.fuel).map_err(|err| {
            BlokError::unexpected(format!("Failed to configure WASI fuel: {err}"), node_id)
        })?;
        // Each invocation gets an independent deadline measured in shared 10ms epoch ticks.
        let deadline_ticks = limits.max_duration_ms.div_ceil(EPOCH_TICK_MS).max(1);
        store.set_epoch_deadline(deadline_ticks);

        let exec_res = async {
            let instance = BlokNode::instantiate_async(&mut store, component, &self.linker)
                .await
                .map_err(|err| map_wasmtime_error(&err, node_id))?;
            instance
                .call_execute(&mut store, &input_json)
                .await
                .map_err(|err| map_wasmtime_error(&err, node_id))
        }
        .await;

        match exec_res? {
            Ok(output) => Ok(output),
            Err(err_json) => Err(parse_guest_error(&err_json, node_id)),
        }
    }
}

fn map_wasmtime_error(err: &wasmtime::Error, node_id: &str) -> BlokError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => BlokError::new(
                "wasi_out_of_fuel",
                format!("WASI component \"{node_id}\" exhausted its compute fuel budget."),
                node_id,
                ErrorCategory::Timeout,
            ),
            Trap::Interrupt => BlokError::timeout(node_id),
            other => BlokError::unexpected(format!("WASI trap in \"{node_id}\": {other}"), node_id),
        };
    }
    BlokError::unexpected(
        format!("WASI execution error in \"{node_id}\": {err}"),
        node_id,
    )
}

fn parse_guest_error(raw: &str, node_id: &str) -> BlokError {
    if let Ok(parsed) = serde_json::from_str::<GuestErrorPayload>(raw) {
        return BlokError::business(parsed.code, parsed.message, node_id);
    }
    BlokError::unexpected(raw, node_id)
}
