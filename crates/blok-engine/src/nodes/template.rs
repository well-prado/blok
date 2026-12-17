//! `render/template@1`: renders `templates/<name>` with `data` (an e-mail body, a page, a
//! message). Values are escaped in an HTML template; see `crate::templates` for the syntax.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::templates::{TEMPLATE_NODE, Template};

pub const ID: &str = TEMPLATE_NODE;

/// Input `{template, data?}`; output `{text}`.
pub fn contract() -> NodeContract {
    let input = BTreeMap::from([
        ("template".to_owned(), JsonSchema::kind("string")),
        ("data".to_owned(), JsonSchema::kind("object")),
    ]);
    let output = BTreeMap::from([("text".to_owned(), JsonSchema::kind("string"))]);
    NodeContract::new(
        ID,
        JsonSchema::object(input, vec!["template".to_owned()]).closed(),
        JsonSchema::object(output, vec!["text".to_owned()]).closed(),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(TemplateNode {
        contract: contract(),
        templates: Arc::clone(&deps.templates),
    }))
}

struct TemplateNode {
    contract: NodeContract,
    templates: Arc<BTreeMap<String, Template>>,
}

#[async_trait]
impl NodeHandler for TemplateNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let name = input
            .get("template")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let template = self.templates.get(name).ok_or_else(|| {
            BlokError::invalid_input(format!("There is no templates/{name}."), ID)
        })?;
        let data = input.get("data").unwrap_or(&Value::Null);
        Ok(json!({ "text": template.render(data) }))
    }
}
