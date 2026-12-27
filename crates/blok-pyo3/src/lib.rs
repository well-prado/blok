//! Thin Python 3 `PyO3` extension delegating 100% of kernel logic to `blok-ffi` (Ring 4).
//!
//! Releases the Python GIL (`py.allow_threads`) during Rust/WASI/gRPC/SQL execution and
//! transparently bridges `snake_case` ⇄ `camelCase` via `blok-ffi` for `BlokModel`.
#![allow(unsafe_code, clippy::needless_pass_by_value)]

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use blok_domain::BlokError;
use blok_ffi::{ForeignErrorPayload, ForeignKernel, ForeignKernelBuilder, next_schedule_run_iso};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use serde_json::Value;

/// Shared multi-threaded Tokio runtime reused by all `BlokKernel` instances.
///
/// Reusing a single runtime avoids thread-pool churn AND prevents a PyO3/Tokio GIL deadlock
/// where `Runtime::drop` under the GIL waits on a cancelled `spawn_blocking` Python callback.
static SHARED_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn shared_runtime() -> PyResult<&'static tokio::runtime::Runtime> {
    if let Some(rt) = SHARED_RUNTIME.get() {
        return Ok(rt);
    }
    let created = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| PyRuntimeError::new_err(format!("Tokio runtime init failed: {e}")))?;
    let _ = SHARED_RUNTIME.set(created);
    SHARED_RUNTIME
        .get()
        .ok_or_else(|| PyRuntimeError::new_err("Tokio runtime initialization failed."))
}

/// The Python callbacks running now.
///
/// A call that times out leaves its callback running on a thread of Tokio. When Python ends
/// meanwhile, `CPython` (3.11 and 3.12) ends that thread with `pthread_exit` as it asks for the GIL
/// again, which Rust cannot unwind: the process aborts (`FATAL: exception not rethrown`). So the
/// end of Python waits for them, as it does for the threads of a `ThreadPoolExecutor`.
struct Callbacks {
    now: Mutex<Running>,
    fewer: Condvar,
}

#[derive(Default)]
struct Running {
    count: usize,
    /// Python is ending: no callback starts any more.
    closed: bool,
}

static CALLBACKS: Callbacks = Callbacks {
    now: Mutex::new(Running {
        count: 0,
        closed: false,
    }),
    fewer: Condvar::new(),
};

/// How long the end of Python waits for a callback that goes on.
const LAST_CALLBACKS: Duration = Duration::from_secs(10);

/// One callback, counted until it is dropped.
struct Callback;

impl Callbacks {
    fn lock(&self) -> MutexGuard<'_, Running> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self) -> Option<Callback> {
        let mut now = self.lock();
        if now.closed {
            return None;
        }
        now.count += 1;
        Some(Callback)
    }

    /// Lets no callback start from here on, and waits for the ones that run.
    fn close(&self) {
        let mut now = self.lock();
        now.closed = true;
        let ended = self
            .fewer
            .wait_timeout_while(now, LAST_CALLBACKS, |now| now.count > 0);
        drop(ended);
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        CALLBACKS.lock().count -= 1;
        CALLBACKS.fewer.notify_all();
    }
}

/// Registered with Python's `atexit`.
#[pyfunction]
fn end_callbacks(py: Python<'_>) {
    py.detach(|| CALLBACKS.close());
}

/// Mutable kernel builder exposed to Python as `blok_pyo3.BlokKernelBuilder()`.
#[pyclass]
pub struct BlokKernelBuilder {
    inner: Mutex<Option<ForeignKernelBuilder>>,
}

impl std::fmt::Debug for BlokKernelBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokKernelBuilder").finish_non_exhaustive()
    }
}

/// Immutable compiled Rust kernel exposed to Python as `blok_pyo3.BlokKernel`.
#[pyclass]
pub struct BlokKernel {
    inner: Arc<ForeignKernel>,
}

impl std::fmt::Debug for BlokKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlokKernel").finish_non_exhaustive()
    }
}

#[pymethods]
impl BlokKernelBuilder {
    #[new]
    fn new() -> Self {
        Self {
            inner: Mutex::new(Some(ForeignKernelBuilder::new())),
        }
    }

    /// Registers a Python callable `(input_json: str, ctx_json: str) -> str` with automatic `snake_case` bridging.
    #[pyo3(signature = (contract_json, handler, snake_case_bridge=true))]
    fn register_python_node(
        &self,
        contract_json: String,
        handler: Py<PyAny>,
        snake_case_bridge: bool,
    ) -> PyResult<()> {
        let py_callable = Arc::new(handler);
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_foreign_node(
                &contract_json,
                Arc::new(move |input, call_ctx| {
                    let callable = Arc::clone(&py_callable);
                    Box::pin(async move {
                        let input_json = serde_json::to_string(&input)
                            .map_err(|e| BlokError::unexpected(e.to_string(), &call_ctx.node_id))?;
                        let ctx_json = serde_json::to_string(&call_ctx)
                            .map_err(|e| BlokError::unexpected(e.to_string(), &call_ctx.node_id))?;
                        let node_id = call_ctx.node_id.clone();
                        tokio::task::spawn_blocking(move || {
                            let Some(_running) = CALLBACKS.enter() else {
                                return Err(BlokError::unexpected("Python is ending.", &node_id));
                            };
                            Python::attach(|py| {
                                let res =
                                    callable.call1(py, (input_json, ctx_json)).map_err(|e| {
                                        BlokError::unexpected(e.value(py).to_string(), &node_id)
                                    })?;
                                let out_str = res.extract::<String>(py).map_err(|e: PyErr| {
                                    BlokError::invalid_output(e.to_string(), &node_id)
                                })?;
                                serde_json::from_str::<Value>(&out_str)
                                    .map_err(|e| BlokError::invalid_output(e.to_string(), &node_id))
                            })
                        })
                        .await
                        .map_err(|e| BlokError::unexpected(e.to_string(), &call_ctx.node_id))?
                    })
                }),
                snake_case_bridge,
            )
            .map_err(map_blok_err)
    }

    /// Registers a sandboxed WASI 0.2 Component node inside the Python host process.
    fn register_wasi_node(
        &self,
        contract_json: String,
        manifest_json: String,
        wasm_bytes: Vec<u8>,
    ) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_wasi_node(&contract_json, &manifest_json, wasm_bytes)
            .map_err(map_blok_err)
    }

    fn register_workflow(&self, id: String, workflow_json: String) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .register_workflow_json(id, &workflow_json)
            .map_err(map_blok_err)
    }

    fn set_built_request(&self, workflow_id: String, schema_json: String) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .set_built_request_json(workflow_id, &schema_json)
            .map_err(map_blok_err)
    }

    fn set_env(&self, key: String, value: String) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.set_env(key, value);
        Ok(())
    }

    fn set_connection(&self, name: String, fields_json: String) -> PyResult<()> {
        let fields: BTreeMap<String, String> = serde_json::from_str(&fields_json)
            .map_err(|e| PyRuntimeError::new_err(format!("Invalid fields JSON: {e}")))?;
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.set_connection(name, fields);
        Ok(())
    }

    fn set_project_runtimes(&self, config_json: String) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?
            .set_project_runtimes_json(&config_json)
            .map_err(map_blok_err)
    }

    fn enable_memory_journal(&self) -> PyResult<()> {
        let mut guard = self.lock_builder()?;
        builder_mut(&mut guard)?.enable_memory_journal();
        Ok(())
    }

    fn build(&self) -> PyResult<BlokKernel> {
        let mut guard = self.lock_builder()?;
        let builder = guard
            .take()
            .ok_or_else(|| PyRuntimeError::new_err("BlokKernelBuilder already built."))?;
        let _ = shared_runtime()?;
        let kernel = builder.build().map_err(map_blok_err)?;
        Ok(BlokKernel {
            inner: Arc::new(kernel),
        })
    }
}

impl BlokKernelBuilder {
    fn lock_builder(&self) -> PyResult<std::sync::MutexGuard<'_, Option<ForeignKernelBuilder>>> {
        self.inner
            .lock()
            .map_err(|_| PyRuntimeError::new_err("Builder lock poisoned."))
    }
}

#[pymethods]
impl BlokKernel {
    #[pyo3(signature = (id, input_json, options_json=None))]
    fn call(
        &self,
        py: Python<'_>,
        id: String,
        input_json: String,
        options_json: Option<String>,
    ) -> PyResult<String> {
        let kernel = Arc::clone(&self.inner);
        let rt = shared_runtime()?;
        py.detach(move || {
            rt.block_on(async move {
                kernel
                    .call_json(&id, &input_json, options_json.as_deref())
                    .await
            })
        })
        .map_err(map_blok_err)
    }

    fn resume_run(&self, py: Python<'_>, run_id: String) -> PyResult<String> {
        let kernel = Arc::clone(&self.inner);
        let rt = shared_runtime()?;
        py.detach(move || rt.block_on(async move { kernel.resume_run_json(&run_id).await }))
            .map_err(map_blok_err)
    }

    #[pyo3(signature = (workflow_id, request_json, raw_body=None, now_ms=None))]
    fn answer_http(
        &self,
        py: Python<'_>,
        workflow_id: String,
        request_json: String,
        raw_body: Option<Vec<u8>>,
        now_ms: Option<u64>,
    ) -> PyResult<String> {
        let kernel = Arc::clone(&self.inner);
        let rt = shared_runtime()?;
        py.detach(move || {
            rt.block_on(async move {
                kernel
                    .answer_http_at_json(&workflow_id, &request_json, raw_body, now_ms)
                    .await
            })
        })
        .map_err(map_blok_err)
    }

    fn openapi(&self, title: String, version: String) -> String {
        self.inner.openapi_json(&title, &version)
    }

    fn discover_host_runtimes(&self) -> String {
        self.inner.discover_host_runtimes_json()
    }

    fn check_project_runtimes(&self, config_json: String) -> PyResult<String> {
        self.inner
            .check_project_runtimes_json(&config_json)
            .map_err(map_blok_err)
    }
}

#[pyfunction]
fn next_schedule_run(
    schedule_expr: String,
    after_iso: String,
    timezone: String,
) -> PyResult<String> {
    next_schedule_run_iso(&schedule_expr, &after_iso, &timezone).map_err(map_blok_err)
}

#[pymodule]
fn blok_pyo3(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<BlokKernelBuilder>()?;
    m.add_class::<BlokKernel>()?;
    m.add_function(wrap_pyfunction!(next_schedule_run, m)?)?;
    let end = wrap_pyfunction!(end_callbacks, m)?;
    m.py().import("atexit")?.call_method1("register", (end,))?;
    Ok(())
}

fn builder_mut(slot: &mut Option<ForeignKernelBuilder>) -> PyResult<&mut ForeignKernelBuilder> {
    slot.as_mut()
        .ok_or_else(|| PyRuntimeError::new_err("BlokKernelBuilder already built."))
}

fn map_blok_err(err: BlokError) -> PyErr {
    let payload =
        serde_json::to_string(&ForeignErrorPayload::from(&err)).unwrap_or_else(|_| err.to_string());
    PyRuntimeError::new_err(payload)
}
