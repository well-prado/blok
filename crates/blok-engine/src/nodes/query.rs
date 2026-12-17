//! `db/query@1`: runs a named query (`queries/<name>.sql`) read-only on the project database and
//! returns its rows. A step types the rows with its `output`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::queries::{NamedQuery, statement};

pub const ID: &str = "db/query@1";

/// Input `{query, params?}`; output `{rows}`.
pub fn contract() -> NodeContract {
    let mut contract = NodeContract::new(ID, query_input(BTreeMap::new()), rows_output(false));
    contract.effects = vec!["db.read".to_owned()];
    contract
}

/// `{query, params?}` and `more`, closed.
pub(crate) fn query_input(more: BTreeMap<String, JsonSchema>) -> JsonSchema {
    let mut props = BTreeMap::from([
        ("query".to_owned(), JsonSchema::kind("string")),
        ("params".to_owned(), JsonSchema::kind("object")),
    ]);
    props.extend(more);
    JsonSchema::object(props, vec!["query".to_owned()]).closed()
}

/// `{rows}`, with `rowsAffected` for a write.
pub(crate) fn rows_output(affected: bool) -> JsonSchema {
    let mut props = BTreeMap::from([("rows".to_owned(), JsonSchema::kind("array"))]);
    if affected {
        props.insert("rowsAffected".to_owned(), JsonSchema::kind("integer"));
    }
    let required = props.keys().cloned().collect();
    JsonSchema::object(props, required).closed()
}

/// Registered when the engine lends the project database.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    deps.sql.as_ref()?;
    Some(Arc::new(QueryNode {
        contract: contract(),
        queries: Arc::clone(&deps.queries),
    }))
}

struct QueryNode {
    contract: NodeContract,
    queries: Arc<BTreeMap<String, NamedQuery>>,
}

#[async_trait]
impl NodeHandler for QueryNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let statement = statement(&self.queries, &input, None, ID)?;
        let db = ctx.sql.as_ref().ok_or_else(|| no_database(ID))?;
        let mut done = db.run(std::slice::from_ref(&statement)).await?;
        let rows = done.pop().map(|r| r.rows).unwrap_or_default();
        Ok(json!({ "rows": rows }))
    }
}

pub(crate) fn no_database(node: &str) -> BlokError {
    BlokError::invalid_input(
        format!("{node} needs the project database (serve --db, or dev)."),
        node,
    )
}
