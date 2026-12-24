//! Types shared by the BLOK Cloud control plane and `blokctl agent`: the wire contract of
//! well-prado/blok-cloud `docs/hosts.md` (version 1), the frozen host command templates, the renderers
//! of a `HostConfig` into host files, and the generation fence. Pure: no I/O, no async runtime.

pub mod generation;
pub mod render;
pub mod sandbox;
pub mod templates;
pub mod types;

pub use types::*;
