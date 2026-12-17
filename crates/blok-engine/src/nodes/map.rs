//! `data/map@1`: builds an object from its inputs, written with `${}` in the workflow (with
//! `each`, one object per item). It returns its inputs as they rendered, and the checker types its
//! output from them, so later steps are checked field by field.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::Value;

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;

pub const ID: &str = "data/map@1";

/// Any object in, the same object out; no effects, so it never makes a run durable.
pub fn contract() -> NodeContract {
    NodeContract::new(ID, JsonSchema::kind("object"), JsonSchema::kind("object"))
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(_deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(MapNode(contract())))
}

struct MapNode(NodeContract);

#[async_trait]
impl NodeHandler for MapNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(input)
    }
}
