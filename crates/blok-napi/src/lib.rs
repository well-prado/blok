//! Thin Node.js / Bun N-API binding delegating 100% of kernel logic to `blok-ffi` (Ring 4).
#![allow(unsafe_code, clippy::needless_pass_by_value)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use blok_domain::BlokError;
use blok_ffi::{ForeignKernel, ForeignKernelBuilder, next_schedule_run_iso};
use napi::Env;
use napi::bindgen_prelude::{Buffer, Error, Result, Status};
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi_derive::napi;
use serde_json::Value;
use tokio::sync::oneshot;

struct JsNodeCall {
    input_json: String,
    ctx_json: String,
    reply: oneshot::Sender<std::result::Result<String, String>>,
}

/// Mutable builder exposed to JS/TS as `new BlokKernelBuilder()`.
#[napi]
pub struct BlokKernelBuilder {
    inner: Mutex<Option<ForeignKernelBuilder>>,
}

impl std::fmt::Debug for BlokKernelBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokKernelBuilder").finish_non_exhaustive()
    }
}

/// Immutable compiled Rust kernel exposed to JS/TS (`await kernel.call(...)`, `await kernel.answerHttp(...)`).
#[napi]
pub struct BlokKernel {
    inner: Arc<ForeignKernel>,
}

impl std::fmt::Debug for BlokKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokKernel").finish_non_exhaustive()
    }
}

impl Default for BlokKernelBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[napi]
impl BlokKernelBuilder {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Some(ForeignKernelBuilder::new())),
        }
    }

    /// Registers an in-process TypeScript/JavaScript node callback `(inputJson, ctxJson, reply) => void`.
    #[napi(
        ts_args_type = "contractJson: string, handler: (inputJson: string, ctxJson: string, reply: (ok: boolean, payload: string) => void) => void"
    )]
    pub fn register_js_node(
        &self,
        env: Env,
        contract_json: String,
        handler: napi::JsFunction,
    ) -> Result<()> {
        let shared_tsfn = Arc::new(make_js_tsfn(env, handler)?);
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_foreign_node(
                &contract_json,
                Arc::new(move |input, call_ctx| {
                    let tsfn = Arc::clone(&shared_tsfn);
                    Box::pin(async move { invoke_js_tsfn(&tsfn, &input, &call_ctx).await })
                }),
                false,
            )
            .map_err(map_blok_err)
    }

    /// Registers a sandboxed WASI 0.2 Component node inside the JS host process.
    #[napi]
    pub fn register_wasi_node(
        &self,
        contract_json: String,
        manifest_json: String,
        wasm_bytes: Buffer,
    ) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_wasi_node(&contract_json, &manifest_json, wasm_bytes.to_vec())
            .map_err(map_blok_err)
    }

    #[napi]
    pub fn register_workflow(&self, id: String, workflow_json: String) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_workflow_json(id, &workflow_json)
            .map_err(map_blok_err)
    }

    #[napi]
    pub fn set_built_request(&self, workflow_id: String, schema_json: String) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .set_built_request_json(workflow_id, &schema_json)
            .map_err(map_blok_err)
    }

    #[napi]
    pub fn set_env(&self, key: String, value: String) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.set_env(key, value);
        Ok(())
    }

    #[napi]
    pub fn set_connection(&self, name: String, fields_json: String) -> Result<()> {
        let fields: BTreeMap<String, String> = serde_json::from_str(&fields_json)
            .map_err(|e| Error::new(Status::InvalidArg, format!("Invalid fields JSON: {e}")))?;
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.set_connection(name, fields);
        Ok(())
    }

    #[napi]
    pub fn set_project_runtimes(&self, config_json: String) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .set_project_runtimes_json(&config_json)
            .map_err(map_blok_err)
    }

    #[napi]
    pub fn enable_memory_journal(&self) -> Result<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.enable_memory_journal();
        Ok(())
    }

    /// Compiles and validates the kernel (including host runtime readiness checks).
    #[napi]
    pub fn build(&self) -> Result<BlokKernel> {
        let mut guard = self.lock_builder()?;
        let builder = guard.take().ok_or_else(|| {
            Error::new(Status::GenericFailure, "BlokKernelBuilder already built.")
        })?;
        let kernel = builder.build().map_err(map_blok_err)?;
        Ok(BlokKernel {
            inner: Arc::new(kernel),
        })
    }

    fn lock_builder(&self) -> Result<std::sync::MutexGuard<'_, Option<ForeignKernelBuilder>>> {
        self.inner
            .lock()
            .map_err(|_| Error::new(Status::GenericFailure, "Builder lock poisoned."))
    }
}

#[napi]
impl BlokKernel {
    #[napi]
    pub async fn call(
        &self,
        id: String,
        input_json: String,
        options_json: Option<String>,
    ) -> Result<String> {
        let kernel = Arc::clone(&self.inner);
        kernel
            .call_json(&id, &input_json, options_json.as_deref())
            .await
            .map_err(map_blok_err)
    }

    #[napi]
    pub async fn resume_run(&self, run_id: String) -> Result<String> {
        let kernel = Arc::clone(&self.inner);
        kernel.resume_run_json(&run_id).await.map_err(map_blok_err)
    }

    #[napi]
    pub async fn answer_http(
        &self,
        workflow_id: String,
        request_json: String,
        raw_body: Option<Buffer>,
        now_ms: Option<i64>,
    ) -> Result<String> {
        let kernel = Arc::clone(&self.inner);
        let clock_ms = now_ms.and_then(|v| u64::try_from(v).ok());
        kernel
            .answer_http_at_json(
                &workflow_id,
                &request_json,
                raw_body.map(|b| b.to_vec()),
                clock_ms,
            )
            .await
            .map_err(map_blok_err)
    }

    #[napi]
    pub fn openapi(&self, title: String, version: String) -> String {
        self.inner.openapi_json(&title, &version)
    }

    #[napi]
    pub fn discover_host_runtimes(&self) -> String {
        self.inner.discover_host_runtimes_json()
    }

    #[napi]
    pub fn check_project_runtimes(&self, config_json: String) -> Result<String> {
        self.inner
            .check_project_runtimes_json(&config_json)
            .map_err(map_blok_err)
    }
}

/// Computes the next RFC 3339 UTC run timestamp for a cron schedule (five fields, or six with seconds) and IANA timezone.
#[napi]
pub fn next_schedule_run(
    schedule_expr: String,
    after_iso: String,
    timezone: String,
) -> Result<String> {
    next_schedule_run_iso(&schedule_expr, &after_iso, &timezone).map_err(map_blok_err)
}

fn make_js_tsfn(
    env: Env,
    handler: napi::JsFunction,
) -> Result<ThreadsafeFunction<JsNodeCall, ErrorStrategy::Fatal>> {
    let mut tsfn: ThreadsafeFunction<JsNodeCall, ErrorStrategy::Fatal> = handler
        .create_threadsafe_function(0, |ctx: ThreadSafeCallContext<JsNodeCall>| {
            let JsNodeCall {
                input_json,
                ctx_json,
                reply,
            } = ctx.value;
            let js_in = ctx.env.create_string(&input_json)?;
            let js_ctx = ctx.env.create_string(&ctx_json)?;
            let resolve_tx = Arc::new(Mutex::new(Some(reply)));
            let cb = ctx
                .env
                .create_function_from_closure("__blok_reply", move |fn_ctx| {
                    let ok: bool = fn_ctx.get::<bool>(0).unwrap_or(false);
                    let payload: String = fn_ctx.get::<String>(1).unwrap_or_default();
                    if let Ok(mut guard) = resolve_tx.lock()
                        && let Some(sender) = guard.take()
                    {
                        let _ = sender.send(if ok { Ok(payload) } else { Err(payload) });
                    }
                    fn_ctx.env.get_undefined()
                })?;
            Ok(vec![
                js_in.into_unknown(),
                js_ctx.into_unknown(),
                cb.into_unknown(),
            ])
        })?;
    tsfn.unref(&env)?;
    Ok(tsfn)
}

async fn invoke_js_tsfn(
    tsfn: &ThreadsafeFunction<JsNodeCall, ErrorStrategy::Fatal>,
    input: &Value,
    call_ctx: &blok_ffi::ForeignCallContext,
) -> std::result::Result<Value, BlokError> {
    let input_json = serde_json::to_string(input)
        .map_err(|e| BlokError::unexpected(e.to_string(), &call_ctx.node_id))?;
    let ctx_json = serde_json::to_string(call_ctx)
        .map_err(|e| BlokError::unexpected(e.to_string(), &call_ctx.node_id))?;
    let (tx, rx) = oneshot::channel();
    tsfn.call(
        JsNodeCall {
            input_json,
            ctx_json,
            reply: tx,
        },
        ThreadsafeFunctionCallMode::Blocking,
    );
    let raw = rx.await.map_err(|_| {
        BlokError::unexpected("JS node callback channel dropped.", &call_ctx.node_id)
    })?;
    match raw {
        Ok(json_out) => serde_json::from_str::<Value>(&json_out)
            .map_err(|e| BlokError::invalid_output(e.to_string(), &call_ctx.node_id)),
        Err(err_msg) => Err(BlokError::unexpected(err_msg, &call_ctx.node_id)),
    }
}

fn builder_mut(slot: &mut Option<ForeignKernelBuilder>) -> Result<&mut ForeignKernelBuilder> {
    slot.as_mut()
        .ok_or_else(|| Error::new(Status::GenericFailure, "BlokKernelBuilder already built."))
}

fn map_blok_err(err: BlokError) -> Error {
    let payload = serde_json::to_string(&blok_ffi::ForeignErrorPayload::from(&err))
        .unwrap_or_else(|_| err.to_string());
    Error::new(Status::GenericFailure, payload)
}
