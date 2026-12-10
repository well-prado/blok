//! Shared DRY foreign-language kernel bridge (`blok-napi` + `blok-pyo3`).
//!
//! Eliminates code duplication between TypeScript (`@blokjs/kernel`) and Python (`blok-kernel`):
//! both thin bindings delegate contract parsing, WASI node registration, foreign async node
//! callbacks, HTTP answering, `OpenAPI` generation, runtime readiness checks, and `snake_case` ⇄
//! `camelCase` key translation to this single crate.
#![forbid(unsafe_code)]

pub mod casing;
pub mod kernel;

pub use casing::{map_json_keys_to_camel, map_json_keys_to_snake, to_camel_case, to_snake_case};
pub use kernel::{
    ForeignCallContext, ForeignErrorPayload, ForeignKernel, ForeignKernelBuilder,
    ForeignNodeCallback, ForeignNodeHandler, next_schedule_run_iso,
};
