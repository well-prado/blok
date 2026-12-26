//! `ai/cost@1`: what a model's answer cost, at the prices of blok.json `ai.prices`. BLOK already
//! adds up what each run uses (ADR 0076); this is for an app that keeps a sum of its own, such as
//! the cost of one conversation.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{AiConfig, AiTokens, BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{Clock, NodeHandler};
use crate::stdlib::{contract as parse, text};

pub const ID: &str = "ai/cost@1";

/// Input `{model, usage}`; output `{costNanos, priced}`.
pub fn contract() -> NodeContract {
    let tokens = |what: &str| json!({ "type": "integer", "minimum": 0, "description": what });
    parse(
        ID,
        json!({
            "description": "What a model's answer cost, from the tokens it used and the project's prices (blok.json ai.prices).",
            "input": { "type": "object", "additionalProperties": false, "required": ["model", "usage"],
                "properties": {
                    "model": { "type": "string", "description": "The model that answered, as the step named it." },
                    "usage": { "type": "object", "description": "The usage a model node answered.",
                        "properties": {
                            "input": tokens("Tokens it read."), "output": tokens("Tokens it wrote."),
                            "cacheRead": tokens("Tokens it read from its cache."), "cacheWrite": tokens("Tokens it kept in its cache."),
                            "inputTokens": tokens("As input."), "outputTokens": tokens("As output.")
                        } }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["costNanos", "priced"],
                "properties": {
                    "costNanos": { "type": "integer", "description": "Billionths of the currency the prices are in; 0 without a price." },
                    "priced": { "type": "boolean", "description": "Whether the model has a price today." }
                } },
            "errors": []
        }),
    )
}

struct Cost {
    contract: NodeContract,
    prices: Arc<AiConfig>,
    clock: Arc<dyn Clock>,
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(Cost {
        contract: contract(),
        prices: Arc::clone(&deps.ai),
        clock: Arc::clone(&deps.clock),
    }))
}

#[async_trait]
impl NodeHandler for Cost {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let now = ctx.now_ms.unwrap_or_else(|| self.clock.now_ms());
        let day = crate::ai_usage::day_text(crate::stdlib_db::now(now));
        let tokens = input.get("usage").and_then(AiTokens::of);
        let price = self.prices.price(text(&input, "model"), &day);
        let cost = price.map(|price| price.cost(tokens.unwrap_or_default()));
        Ok(json!({ "costNanos": cost.unwrap_or(0), "priced": cost.is_some() }))
    }
}
