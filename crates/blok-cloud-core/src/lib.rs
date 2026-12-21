//! Types shared by the BLOK Cloud control plane and `blokctl agent`: the wire contract of
//! well-prado/blok-cloud `docs/hosts.md` (version 1). Pure: no I/O, no async runtime.

pub mod types;

pub use types::*;
