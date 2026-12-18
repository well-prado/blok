//! CLI command modules cleanly separated by domain.

pub(crate) mod auth_config;
pub mod build;
pub mod catalog;
pub mod client;
pub mod cloud;
pub mod deploy;
pub mod dev;
pub(crate) mod dev_reload;
pub(crate) mod dev_vm;
pub(crate) mod dev_vm_bundle;
pub(crate) mod dev_vm_image;
pub mod engine_loader;
pub(crate) mod managed;
pub mod marketplace;
pub mod migrate;
pub mod monitor;
pub mod obs;
pub mod obs_templates;
pub(crate) mod release_notes;
pub(crate) mod retention;
pub mod runtime;
pub mod scaffold;
pub mod scaffold_templates;
pub(crate) mod self_update;
pub mod upgrade;
pub mod workflow;
