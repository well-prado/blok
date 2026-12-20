//! `db/claim@1`: takes up to `limit` due rows of an app table and leases them, so replicas and
//! concurrent runs never work on the same row: a row is due when its `dueColumn` is at or before
//! now and its `leaseColumn` is null or past. Claimed rows get `leaseColumn = now + leaseMs` and
//! come back whole, oldest due first; a row whose work fails comes due again when its lease ends,
//! and the work that succeeds moves `dueColumn` on (or deletes the row) with `db/write@1`. Both
//! columns hold milliseconds since 1970 (`BIGINT`). On Postgres the rows are picked with `FOR
//! UPDATE SKIP LOCKED`, so claimers never wait on each other; SQLite has one writer at a time.
//! Table and column names are checked (`[a-z_][a-z0-9_]*`, never a `blok_` table) and quoted:
//! the node writes no SQL it was given.

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::NodeHandler;
use crate::stdlib::contract as parse;
use crate::stdlib_db::{
    INVALID, MAX_MS, bounded, database, db_node, is_postgres, iso_ms, statement,
};

pub const ID: &str = "db/claim@1";

const MAX_ROWS: i64 = 1_000;
const MAX_FILTERS: usize = 16;

/// Input `{table, dueColumn, leaseColumn, idColumn?, limit?, leaseMs?, where?}`; output `{rows,
/// count, leaseUntil}`.
pub fn contract() -> NodeContract {
    let name = json!({ "type": "string", "pattern": "^[a-z_][a-z0-9_]*$", "maxLength": 63 });
    parse(
        ID,
        json!({
            "description": "Claims up to limit due rows of an app table with a lease (FOR UPDATE SKIP LOCKED on Postgres), so concurrent runs never take the same row.",
            "input": { "type": "object", "additionalProperties": false, "required": ["table", "dueColumn", "leaseColumn"],
                "properties": {
                    "table": name,
                    "dueColumn": name,
                    "leaseColumn": name,
                    "idColumn": { "type": "string", "pattern": "^[a-z_][a-z0-9_]*$", "maxLength": 63, "default": "id",
                        "description": "A column that tells rows apart (the primary key)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_ROWS, "default": 10 },
                    "leaseMs": { "type": "integer", "minimum": 1, "maximum": MAX_MS, "default": 60_000 },
                    "where": { "type": "object", "description": "Column = value filters (null matches IS NULL).",
                        "additionalProperties": { "type": ["string", "number", "boolean", "null"] } }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["rows", "count", "leaseUntil"],
                "properties": {
                    "rows": { "type": "array", "items": { "type": "object" } },
                    "count": { "type": "integer" },
                    "leaseUntil": { "type": "string", "description": "When the claimed rows come due again unless done." }
                } },
            "effects": ["db"],
            "errors": [INVALID],
            "errorMeanings": { "invalid_input": "A table or column name is not [a-z_][a-z0-9_]* (or names a blok_ table), a where value is not a scalar, or a number is out of range." }
        }),
    )
}

pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    db_node(contract(), run, deps)
}

fn run<'a>(
    input: &'a Value,
    ctx: &'a NodeContext,
    now: i64,
) -> BoxFuture<'a, Result<Value, BlokError>> {
    Box::pin(claim(input, ctx, now))
}

/// What to claim, every name checked.
#[derive(Debug, Clone, PartialEq)]
struct Claim {
    table: String,
    id: String,
    due: String,
    lease: String,
    filters: Vec<(String, Value)>,
}

async fn claim(input: &Value, ctx: &NodeContext, now: i64) -> Result<Value, BlokError> {
    let plan = Claim::read(input).map_err(|why| ctx.fail(INVALID, why))?;
    let limit = bounded(input, "limit", (1, MAX_ROWS), Some(10), ctx)?;
    let lease_ms = bounded(input, "leaseMs", (1, MAX_MS), Some(60_000), ctx)?;
    let until = now.saturating_add(lease_ms);
    let db = database(ctx, ID)?;
    let (sql, params) = plan.sql(is_postgres(&db).await?, until, now, limit);
    let mut done = db.run(&[statement(&sql, params)]).await?;
    let mut rows: Vec<Map<String, Value>> = done.pop().map(|r| r.rows).unwrap_or_default();
    rows.sort_by(|a, b| {
        plan.order(a)
            .partial_cmp(&plan.order(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let count = rows.len();
    Ok(json!({ "rows": rows, "count": count, "leaseUntil": iso_ms(until) }))
}

/// A table or column name the node may quote: lowercase, digits and `_`, at most 63 bytes.
fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let first = chars.next();
    name.len() <= 63
        && first.is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl Claim {
    fn read(input: &Value) -> Result<Self, String> {
        let name = |field: &str, default: Option<&str>| -> Result<String, String> {
            let given = input.get(field).and_then(Value::as_str).or(default);
            match given {
                Some(name) if identifier(name) => Ok(name.to_owned()),
                _ => Err(format!(
                    "\"{field}\" must be a name like order_items ([a-z_][a-z0-9_]*)."
                )),
            }
        };
        let table = name("table", None)?;
        if table.starts_with("blok_") {
            return Err(format!("\"{table}\" is one of BLOK's own tables."));
        }
        let mut filters = Vec::new();
        let given = input.get("where").and_then(Value::as_object);
        for (column, value) in given.into_iter().flatten() {
            if !identifier(column) || value.is_array() || value.is_object() {
                return Err(format!(
                    "\"where\" filter \"{column}\" must name a column and hold a scalar."
                ));
            }
            filters.push((column.clone(), value.clone()));
        }
        if filters.len() > MAX_FILTERS {
            return Err(format!("\"where\" takes at most {MAX_FILTERS} filters."));
        }
        Ok(Self {
            table,
            id: name("idColumn", Some("id"))?,
            due: name("dueColumn", None)?,
            lease: name("leaseColumn", None)?,
            filters,
        })
    }

    /// `$1` the new lease, `$2` now, `$3` the limit, then the filters. The outer `UPDATE` checks
    /// the row again: under Postgres' READ COMMITTED a row another claimer leased while this one
    /// waited for it is re-read and skipped (the SQLite form, should it ever run on Postgres).
    fn sql(&self, postgres: bool, until: i64, now: i64, limit: i64) -> (String, Vec<Value>) {
        let (t, id, due, lease) = (&self.table, &self.id, &self.due, &self.lease);
        let mut params = vec![json!(until), json!(now), json!(limit)];
        let mut due_now = format!("\"{due}\" <= $2 AND (\"{lease}\" IS NULL OR \"{lease}\" <= $2)");
        for (column, value) in &self.filters {
            if value.is_null() {
                let _ = write!(due_now, " AND \"{column}\" IS NULL");
            } else {
                params.push(value.clone());
                let _ = write!(due_now, " AND \"{column}\" = ${}", params.len());
            }
        }
        let skip = if postgres {
            " FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE \"{t}\" SET \"{lease}\" = $1 WHERE \"{id}\" IN (SELECT \"{id}\" FROM \"{t}\" \
             WHERE {due_now} ORDER BY \"{due}\", \"{id}\" LIMIT $3{skip}) AND {due_now} RETURNING *"
        );
        (sql, params)
    }

    /// Oldest due first, as the rows were picked.
    fn order(&self, row: &Map<String, Value>) -> (f64, String) {
        let due = row
            .get(&self.due)
            .and_then(Value::as_f64)
            .unwrap_or(f64::MAX);
        let id = row.get(&self.id).map(Value::to_string).unwrap_or_default();
        (due, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_and_quoted() {
        let ok = json!({ "table": "jobs", "dueColumn": "due_at", "leaseColumn": "lease_until",
            "where": { "queue": "mail", "done_at": null } });
        let plan = Claim::read(&ok).unwrap_or_else(|e| unreachable!("{e}"));
        let (sql, params) = plan.sql(true, 70, 10, 5);
        assert_eq!(
            sql,
            "UPDATE \"jobs\" SET \"lease_until\" = $1 WHERE \"id\" IN (SELECT \"id\" FROM \"jobs\" \
             WHERE \"due_at\" <= $2 AND (\"lease_until\" IS NULL OR \"lease_until\" <= $2) AND \"done_at\" IS NULL AND \"queue\" = $4 \
             ORDER BY \"due_at\", \"id\" LIMIT $3 FOR UPDATE SKIP LOCKED) AND \"due_at\" <= $2 AND (\"lease_until\" IS NULL OR \"lease_until\" <= $2) \
             AND \"done_at\" IS NULL AND \"queue\" = $4 RETURNING *"
        );
        assert_eq!(params, vec![json!(70), json!(10), json!(5), json!("mail")]);
        for bad in [
            json!({ "table": "Jobs", "dueColumn": "d", "leaseColumn": "l" }),
            json!({ "table": "jobs; drop", "dueColumn": "d", "leaseColumn": "l" }),
            json!({ "table": "blok_runs", "dueColumn": "d", "leaseColumn": "l" }),
            json!({ "table": "jobs", "dueColumn": "d\"", "leaseColumn": "l" }),
            json!({ "table": "jobs", "dueColumn": "d", "leaseColumn": "l", "where": { "a b": 1 } }),
            json!({ "table": "jobs", "dueColumn": "d", "leaseColumn": "l", "where": { "a": [1] } }),
        ] {
            assert!(Claim::read(&bad).is_err(), "{bad}");
        }
    }
}
