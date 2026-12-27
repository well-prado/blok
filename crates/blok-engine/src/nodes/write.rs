//! `db/write@1`: runs a named query (`queries/<name>.sql`) that may write, on the project
//! database, or on the one its step's `db` connection names (ADR 0032). With `expect`, a statement that touches another number of rows rolls back and fails
//! with `sql_expect_failed` (a route maps it, `"errors": { "sql_expect_failed": 404 }`).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::query::{database, other_database, query_input, rows_output};
use crate::context::NodeContext;
use crate::ports::{CODE_SQL_EXPECT_FAILED, ExternalSql, NodeHandler, SqlExpect};
use crate::queries::{NamedQuery, statement};

pub const ID: &str = "db/write@1";

/// Input `{query, params?, expect?}`; output `{rows, rowsAffected}`.
pub fn contract() -> NodeContract {
    let expect = BTreeMap::from([("expect".to_owned(), JsonSchema::kind("integer"))]);
    let mut contract = NodeContract::new(ID, query_input(expect), rows_output(true));
    contract.effects = vec!["db".to_owned()];
    contract.errors = vec![CODE_SQL_EXPECT_FAILED.to_owned()];
    contract.error_inputs =
        BTreeMap::from([(CODE_SQL_EXPECT_FAILED.to_owned(), vec!["expect".to_owned()])]);
    contract.connections = other_database();
    contract
}

/// Registered when the engine lends the project database or reaches others.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    node(contract(), deps)
}

/// The writer under `contract`: this node, or `db/touch@1`.
pub(super) fn node(contract: NodeContract, deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    if deps.sql.is_none() && deps.external_sql.is_none() {
        return None;
    }
    Some(Arc::new(WriteNode {
        contract,
        queries: Arc::clone(&deps.queries),
        external: deps.external_sql.clone(),
    }))
}

struct WriteNode {
    contract: NodeContract,
    queries: Arc<BTreeMap<String, NamedQuery>>,
    external: Option<Arc<dyn ExternalSql>>,
}

#[async_trait]
impl NodeHandler for WriteNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    fn with_queries(
        &self,
        queries: &Arc<BTreeMap<String, NamedQuery>>,
    ) -> Option<Arc<dyn NodeHandler>> {
        Some(Arc::new(Self {
            contract: self.contract.clone(),
            queries: Arc::clone(queries),
            external: self.external.clone(),
        }))
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let expect = input
            .get("expect")
            .and_then(Value::as_u64)
            .map(|rows| SqlExpect { rows });
        let statement = statement(&self.queries, &input, expect, &self.contract.id)?;
        let (db, _) = database(ctx, self.external.as_ref(), &self.contract.id).await?;
        let done = db.run(std::slice::from_ref(&statement)).await?;
        let (rows, affected) = done
            .into_iter()
            .next()
            .map_or((Vec::new(), 0), |r| (r.rows, r.rows_affected));
        Ok(json!({ "rows": rows, "rowsAffected": affected }))
    }
}
