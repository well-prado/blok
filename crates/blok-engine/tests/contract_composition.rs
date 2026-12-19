//! CORE-47: a node contract's `anyOf`/`oneOf`/`allOf` is applied together with the keywords next
//! to it (`required`, `properties`, `additionalProperties`), so input outside the contract is
//! refused before the handler runs.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

struct Charge(NodeContract);

#[async_trait]
impl NodeHandler for Charge {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "got": input }))
    }
}

fn charge() -> Arc<Charge> {
    Arc::new(Charge(
        serde_json::from_value(json!({
            "id": "pay/charge@1",
            "input": {
                "type": "object",
                "properties": {
                    "amount": { "type": "integer", "minimum": 1 },
                    "pix": { "type": "string" },
                    "card": { "type": "string" }
                },
                "required": ["amount"],
                "additionalProperties": false,
                "oneOf": [ { "required": ["pix"] }, { "required": ["card"] } ]
            },
            "output": { "type": "object" }
        }))
        .unwrap(),
    ))
}

#[tokio::test]
async fn keywords_next_to_one_of_refuse_out_of_contract_input() {
    let (engine, _) = EngineBuilder::new().node(charge()).build().unwrap();
    let call = |body: Value| engine.call("pay/charge@1", body);

    let ok = call(json!({ "amount": 10, "pix": "key" })).await.unwrap();
    assert_eq!(ok, json!({ "got": { "amount": 10, "pix": "key" } }));

    for body in [
        json!({ "pix": "key" }),
        json!({ "amount": 0, "pix": "key" }),
        json!({ "amount": 10, "pix": "key", "admin": true }),
        json!({ "amount": 10 }),
        json!({ "amount": 10, "pix": "key", "card": "c" }),
    ] {
        let err = call(body.clone()).await.unwrap_err();
        assert_eq!(err.code, "invalid_input", "{body}: {}", err.message);
    }
}
