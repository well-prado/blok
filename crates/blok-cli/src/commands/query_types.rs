//! Types from the database for named queries (ADR 0046, BLOK-211/212): `blokctl check` applies
//! the project's migrations to a scratch database (a SQLite file, or with `--db <server>` a fresh
//! Postgres database), has it describe every `queries/<name>.sql`, and gives each `db/query@1` /
//! `db/write@1` step that runs one by name the rows it really returns: a closed object of its
//! columns, so `${orders.rows.0.totl}` is a check error. It also writes `.blok/queries.d.ts`, a
//! row type per query for TypeScript handlers. A query the database cannot describe stays untyped.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use blok_domain::{Branch, Entry, JsonSchema, Step, Workflow};
use blok_store_sql::{DescribedColumn, ScratchDatabase, SqlStore, describe_queries};
use serde_json::json;

use crate::workflow_types::ts_type;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Each query's columns, by its name under `queries/`. `Err` says why nothing was described (a
/// migration the scratch database refused): the check then goes on with untyped rows.
pub(crate) async fn describe_project(
    project_dir: &Path,
    texts: &BTreeMap<String, String>,
    server: Option<&str>,
) -> Result<BTreeMap<String, Vec<DescribedColumn>>, String> {
    let queries: BTreeMap<String, String> = texts
        .iter()
        .filter_map(|(name, text)| {
            Some((name.clone(), blok_engine::queries::parse(text).ok()?.sql))
        })
        .collect();
    if queries.is_empty() {
        return Ok(BTreeMap::new());
    }
    let name = format!(
        "blok_check_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    if let Some(server) = server {
        let scratch = ScratchDatabase::create(server, &name)
            .await
            .map_err(|e| e.message)?;
        let url = scratch.url().to_owned();
        let described = migrate_and_describe(project_dir, &url, &queries).await;
        scratch.drop_database().await.ok();
        return described;
    }
    let file = std::env::temp_dir().join(format!("{name}.sqlite"));
    let url = format!("sqlite:{}?mode=rwc", file.display());
    let described = migrate_and_describe(project_dir, &url, &queries).await;
    for suffix in ["", "-wal", "-shm"] {
        std::fs::remove_file(format!("{}{suffix}", file.display())).ok();
    }
    described
}

async fn migrate_and_describe(
    project_dir: &Path,
    url: &str,
    queries: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<DescribedColumn>>, String> {
    let store = SqlStore::connect(url).await.map_err(|e| e.message)?;
    let applied = crate::commands::migrate::apply(&store, project_dir).await;
    drop(store);
    applied.map_err(|e| e.message)?;
    describe_queries(url, queries).await.map_err(|e| e.message)
}

/// The row a query returns as a JSON schema: a closed object of its columns, each typed only
/// when the database proves it is never null (a nullable value would refuse every input it
/// fills today), the rest any value.
pub(crate) fn row_schema(columns: &[DescribedColumn]) -> JsonSchema {
    let properties = columns
        .iter()
        .map(|c| {
            let schema = match (c.kind, c.nullable) {
                (Some(kind), Some(false)) => JsonSchema::kind(kind),
                _ => JsonSchema::any(),
            };
            (c.name.clone(), schema)
        })
        .collect();
    JsonSchema::object(properties, Vec::new()).closed()
}

/// Gives each step that runs a described query by name, on the project's own database and with
/// no `output` of its own, its rows' schema; returns how many steps it typed.
pub(crate) fn type_query_steps(
    workflows: &mut [(String, Workflow)],
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> usize {
    let mut typed = 0;
    for (_, workflow) in workflows.iter_mut() {
        visit_mut(&mut workflow.steps, &mut |step| {
            if let Some(schema) = step_rows(step, described) {
                step.output = Some(Box::new(schema));
                typed += 1;
            }
        });
    }
    typed
}

fn step_rows(
    step: &Step,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> Option<JsonSchema> {
    let write = match step.node.as_str() {
        "db/query@1" => false,
        "db/write@1" => true,
        _ => return None,
    };
    if step.output.is_some() || !step.connect.is_empty() {
        return None;
    }
    let name = step
        .inputs
        .iter()
        .find(|(key, _)| key.as_str() == "query")
        .and_then(|(_, value)| value.as_str())
        .filter(|name| !name.contains("${"))?;
    let columns = described.get(name)?;
    if columns.is_empty() {
        return None;
    }
    let mut props = BTreeMap::from([("rows".to_owned(), JsonSchema::array(row_schema(columns)))]);
    if write {
        props.insert("rowsAffected".to_owned(), JsonSchema::kind("integer"));
    }
    Some(JsonSchema::object(props, vec!["rows".to_owned()]).closed())
}

fn visit_mut(entries: &mut [Entry], each: &mut impl FnMut(&mut Step)) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                each(step);
                for nested in [&mut step.on_error, &mut step.undo].into_iter().flatten() {
                    visit_mut(nested, each);
                }
            }
            Entry::Parallel { parallel } => visit_mut(parallel, each),
            Entry::Transaction(tx) => visit_mut(&mut tx.steps, each),
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    match branch {
                        Branch::If { steps, .. } | Branch::Else { steps } => {
                            visit_mut(steps, each);
                        }
                    }
                }
            }
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

/// `.blok/queries.d.ts`: `QueryRow<"orders/get">` is the row `queries/orders/get.sql` returns, a
/// nullable column `T | null`, for a TypeScript handler that runs the query's text itself.
pub(crate) fn write_query_types(
    project_dir: &Path,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> std::io::Result<()> {
    let mut out = String::from(
        "// Written by `blokctl check` from the migrated database (ADR 0046). Do not edit.\n\
         export interface QueryRows {\n",
    );
    for (name, columns) in described {
        let _ = writeln!(out, "  {}: {{", json!(name));
        for column in columns {
            let ty = column.kind.map_or_else(
                || "unknown".to_owned(),
                |kind| ts_type(&json!({ "type": kind })),
            );
            let ty = if column.nullable == Some(false) {
                ty
            } else {
                format!("{ty} | null")
            };
            let _ = writeln!(out, "    {}: {ty};", json!(column.name));
        }
        out.push_str("  };\n");
    }
    out.push_str("}\nexport type QueryRow<Q extends keyof QueryRows> = QueryRows[Q];\n");
    let dir = project_dir.join(".blok");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("queries.d.ts"), out)?;
    std::fs::write(dir.join(QUERIES_JSON), rows_json(described))
}

/// The file the compiled languages' row types come from (BLOK-215): written by `check`, read at
/// build time, when there is no database. Commit it, so an image builds the same types.
const QUERIES_JSON: &str = "queries.json";

/// `.blok/queries.json`: each query's row as a JSON schema, every column present, a nullable one
/// `[type, "null"]` and one the database cannot type any value.
fn rows_json(described: &BTreeMap<String, Vec<DescribedColumn>>) -> String {
    let rows: serde_json::Map<String, serde_json::Value> = described
        .iter()
        .map(|(name, columns)| {
            let properties: serde_json::Map<String, serde_json::Value> = columns
                .iter()
                .map(|c| {
                    let schema = match (c.kind, c.nullable) {
                        (None, _) => json!({}),
                        (Some(kind), Some(false)) => json!({ "type": kind }),
                        (Some(kind), _) => json!({ "type": [kind, "null"] }),
                    };
                    (c.name.clone(), schema)
                })
                .collect();
            let required: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            let row = json!({ "type": "object", "additionalProperties": false,
                "required": required, "properties": properties });
            (name.clone(), row)
        })
        .collect();
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(rows)).unwrap_or_default();
    text + "\n"
}

/// The rows `.blok/queries.json` holds, for the types of nodes that run SQL; none without it.
pub(crate) fn query_rows(project_dir: &Path) -> Vec<(String, blok_domain::Shape)> {
    let Ok(text) = std::fs::read_to_string(project_dir.join(".blok").join(QUERIES_JSON)) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(rows)) = serde_json::from_str(&text) else {
        return Vec::new();
    };
    rows.iter()
        .map(|(name, schema)| (name.clone(), blok_domain::Shape::of(schema)))
        .collect()
}
