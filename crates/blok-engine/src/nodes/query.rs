//! `db/query@1`: runs a named query (`queries/<name>.sql`) read-only on the project database, or
//! on the one its step's `db` connection names (ADR 0032), and returns its rows. A step types the
//! rows with its `output`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ConnectionRequirement, JsonSchema, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{CODE_SQL_EXPECT_FAILED, ExternalSql, NodeHandler, SqlExpect, SqlGateway};
use crate::queries::{NamedQuery, statement};

pub const ID: &str = "db/query@1";
/// The optional connection naming another database: `{ "url": "postgres://..." }` (ADR 0032).
pub(crate) const DB: &str = "db";

/// Input `{query, params?, expect?}`; output `{rows}`. With `expect`, another number of rows
/// fails with `sql_expect_failed`: `"expect": 1` reads one row or answers not found.
pub fn contract() -> NodeContract {
    let expect = BTreeMap::from([("expect".to_owned(), JsonSchema::kind("integer"))]);
    let mut contract = NodeContract::new(ID, query_input(expect), rows_output(false));
    contract.effects = vec!["db.read".to_owned()];
    contract.errors = vec![CODE_SQL_EXPECT_FAILED.to_owned()];
    contract.error_inputs =
        BTreeMap::from([(CODE_SQL_EXPECT_FAILED.to_owned(), vec!["expect".to_owned()])]);
    contract.connections = other_database();
    contract
}

pub(crate) fn other_database() -> BTreeMap<String, ConnectionRequirement> {
    let db = ConnectionRequirement {
        provider: "sql".to_owned(),
        optional: true,
    };
    BTreeMap::from([(DB.to_owned(), db)])
}

/// The database a step runs on, and whether it is another one: the one its `db` connection
/// names, else the project's.
pub(crate) async fn database(
    ctx: &NodeContext,
    external: Option<&Arc<dyn ExternalSql>>,
    node: &str,
) -> Result<(Arc<dyn SqlGateway>, bool), BlokError> {
    let Some(fields) = ctx.connections.get(DB) else {
        let db = ctx.sql.clone().ok_or_else(|| no_database(node))?;
        return Ok((db, false));
    };
    let url = fields.get("url").ok_or_else(|| {
        let msg = format!("The \"db\" connection of {node} has no url field.");
        BlokError::invalid_input(msg, node)
    })?;
    let external = external.ok_or_else(|| {
        BlokError::invalid_input(format!("{node} cannot reach other databases here."), node)
    })?;
    Ok((external.gateway(url).await?, true))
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

/// Registered when the engine lends the project database or reaches others.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    if deps.sql.is_none() && deps.external_sql.is_none() {
        return None;
    }
    Some(Arc::new(QueryNode {
        contract: contract(),
        queries: Arc::clone(&deps.queries),
        external: deps.external_sql.clone(),
    }))
}

struct QueryNode {
    contract: NodeContract,
    queries: Arc<BTreeMap<String, NamedQuery>>,
    external: Option<Arc<dyn ExternalSql>>,
}

#[async_trait]
impl NodeHandler for QueryNode {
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
        let statement = statement(&self.queries, &input, expect, ID)?;
        let (db, other) = database(ctx, self.external.as_ref(), ID).await?;
        // The project's gateway is lent read-only to db.read steps already; another database's
        // is not, so it reads in a transaction that refuses writes.
        let statements = std::slice::from_ref(&statement);
        let mut done = if other {
            db.read(statements).await?
        } else {
            db.run(statements).await?
        };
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
