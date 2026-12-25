//! `answer/write@1`: sends one piece of a streamed answer (ADR 0071): that the work began, what it
//! is doing now, a part made by a step whose own node writes none. Its step has a `stream`.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;

pub const ID: &str = "answer/write@1";

/// Input `{data}`; output `{written}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Sends one piece of a streamed answer to the caller now, while later steps still work. Its step needs a \"stream\".",
            "input": { "type": "object", "additionalProperties": false, "required": ["data"],
                "properties": { "data": { "description": "The piece: any JSON, ${chunk} in the step's stream." } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["written"],
                "properties": { "written": { "type": "boolean", "description": "false when nobody listens: a queue's run, a step with no stream." } } },
            "writes": {}
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(_: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(AnswerWrite {
        contract: contract(),
    }))
}

struct AnswerWrite {
    contract: NodeContract,
}

#[async_trait]
impl NodeHandler for AnswerWrite {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if let Some(writer) = &ctx.write {
            let piece = input.get("data").cloned().unwrap_or(Value::Null);
            writer.write(piece).await?;
        }
        Ok(json!({ "written": ctx.write.is_some() }))
    }
}
