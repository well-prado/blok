//! `workflow/describe@1` (BLOK-419): what workflows of the project say of themselves, by id: a
//! name, a sentence and the schema of what they take. It is how a list of workflow ids becomes a
//! list of tools a model may call with `run/start@1`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow, WorkflowShape};
use blok_domain::{tool_input, tool_name};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::plan::idle_workflows;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;

pub const ID: &str = "workflow/describe@1";

/// What the loaded workflows say of themselves, by id. An edit of the project (`blokctl dev`)
/// fills it again.
#[derive(Default)]
pub(crate) struct Cards(RwLock<BTreeMap<String, Card>>);

struct Card {
    says: Value,
    never_store: bool,
}

impl Cards {
    pub(crate) fn fill(
        &self,
        workflows: &[(String, Workflow)],
        shapes: &BTreeMap<String, WorkflowShape>,
        contracts: &BTreeMap<String, NodeContract>,
        native: &BTreeSet<String>,
    ) {
        let idle = idle_workflows(workflows, contracts, native);
        let cards = workflows
            .iter()
            .map(|(id, wf)| {
                let card = Card {
                    says: card(id, wf, shapes.get(id), !idle.contains(id)),
                    never_store: wf.never_store,
                };
                (id.clone(), card)
            })
            .collect();
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cards;
    }

    fn get(&self, id: &str) -> Option<Value> {
        let cards = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cards.get(id).map(|card| card.says.clone())
    }

    /// Whether the workflow has `neverStore` (ADR 0083).
    pub(crate) fn never_stores(&self, id: &str) -> bool {
        let cards = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cards.get(id).is_some_and(|card| card.never_store)
    }
}

fn card(id: &str, wf: &Workflow, shape: Option<&WorkflowShape>, acts: bool) -> Value {
    let mcp = wf.trigger.as_ref().and_then(|t| t.mcp.as_ref());
    let description = mcp
        .and_then(|m| m.description.as_ref())
        .or(wf.description.as_ref())
        .unwrap_or(&wf.name);
    json!({
        "id": id,
        "name": tool_name(id, wf),
        "title": mcp.and_then(|m| m.title.clone()),
        "description": description,
        "input": tool_input(wf, shape),
        "acts": acts,
    })
}

/// Input `{ids}`; output `{workflows: [{id, name, title, description, input, acts}]}`, in that order.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "What workflows of the project say of themselves: name, description and the JSON Schema of their request.body. For a list of tools a model may call.",
            "input": { "type": "object", "additionalProperties": false, "required": ["ids"],
                "properties": {
                    "ids": { "type": "array", "maxItems": 200, "items": { "type": "string" },
                        "description": "Workflow ids (workflows/refunds/create@1)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["workflows"],
                "properties": { "workflows": { "type": "array", "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["id", "name", "title", "description", "input", "acts"],
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string", "description": "Its mcp trigger's tool, else its path with _ for -." },
                        "title": { "type": ["string", "null"] },
                        "description": { "type": "string", "description": "Its mcp trigger's, else the workflow's own." },
                        "input": { "type": "object", "description": "The body its mcp or http trigger declares, else the fields its steps read." },
                        "acts": { "type": "boolean", "description": "False when it surely does nothing but compute and read: each step is a built-in node with no other effect, in the workflows it calls too." }
                    } } } } },
            "errors": ["not_found"],
            "errorMeanings": { "not_found": "The project has no workflow by one of the ids." }
        }),
    )
}

struct Describe {
    contract: NodeContract,
    cards: Arc<Cards>,
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(Describe {
        contract: contract(),
        cards: Arc::clone(&deps.cards),
    }))
}

#[async_trait]
impl NodeHandler for Describe {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let ids = input["ids"].as_array().map_or(&[][..], Vec::as_slice);
        let mut workflows = Vec::with_capacity(ids.len());
        for id in ids.iter().filter_map(Value::as_str) {
            let card = self.cards.get(id).ok_or_else(|| {
                let msg = format!("The project has no workflow \"{id}\".");
                BlokError::new("not_found", msg, ID, ErrorCategory::Configuration)
            })?;
            workflows.push(card);
        }
        Ok(json!({ "workflows": workflows }))
    }
}
