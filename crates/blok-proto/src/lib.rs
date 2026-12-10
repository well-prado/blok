//! Single canonical protobuf/gRPC codegen for `proto/blok/runtime/v1/runtime.proto`
//! and conversions to `blok-domain` (Ring 3).
#![forbid(unsafe_code)]

pub mod codec;

/// Generated `tonic`/`prost` types and stubs for `blok.runtime.v1`.
#[allow(
    clippy::all,
    clippy::pedantic,
    missing_debug_implementations,
    unreachable_pub
)]
pub mod v1 {
    tonic::include_proto!("blok.runtime.v1");
}

pub use codec::{
    blok_error_from_proto, blok_error_to_proto, contract_from_descriptor, descriptor_from_contract,
};
