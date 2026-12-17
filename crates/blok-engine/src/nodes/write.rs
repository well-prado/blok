//! `db/write@1`: runs a named query (`queries/<name>.sql`) that may write, on the project
//! database. With `expect`, a statement that touches another number of rows rolls back and fails
//! with `sql_expect_failed` (a route maps it, `"errors": { "sql_expect_failed": 404 }`).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::query::{no_database, query_input, rows_output};
use crate::context::NodeContext;
use crate::ports::{CODE_SQL_EXPECT_FAILED, NodeHandler, SqlExpect};
use crate::queries::{NamedQuery, statement};

pub const ID: &str = "db/write@1";

/// Input `{query, params?, expect?}`; output `{rows, rowsAffected}`.
pub fn contract() -> NodeContract {
    let expect = BTreeMap::from([("expect".to_owned(), JsonSchema::kind("integer"))]);
    let mut contract = NodeContract::new(ID, query_input(expect), rows_output(true));
    contract.effects = vec!["db".to_owned()];
    contract.errors = vec![CODE_SQL_EXPECT_FAILED.to_owned()];
    contract
}

/// Registered when the engine lends the project database.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    deps.sql.as_ref()?;
    Some(Arc::new(WriteNode {
        contract: contract(),
        queries: Arc::clone(&deps.queries),
    }))
}

struct WriteNode {
    contract: NodeContract,
    queries: Arc<BTreeMap<String, NamedQuery>>,
}

#[async_trait]
impl NodeHandler for WriteNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let expect = input
            .get("expect")
            .and_then(Value::as_u64)
            .map(|rows| SqlExpect { rows });
        let statement = statement(&self.queries, &input, expect, ID)?;
        let db = ctx.sql.as_ref().ok_or_else(|| no_database(ID))?;
        let done = db.run(std::slice::from_ref(&statement)).await?;
        let (rows, affected) = done
            .into_iter()
            .next()
            .map_or((Vec::new(), 0), |r| (r.rows, r.rows_affected));
        Ok(json!({ "rows": rows, "rowsAffected": affected }))
    }
}
