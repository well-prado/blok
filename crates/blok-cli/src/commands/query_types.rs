//! Types from the database for named queries (ADR 0046, BLOK-211/212): `blokctl check` applies
//! the project's migrations to a scratch database (a SQLite file, or with `--db <server>` a fresh
//! Postgres database), has it describe every `queries/<name>.sql`, and gives each `db/query@1` /
//! `db/write@1` step that runs one by name the rows it really returns: a closed object of its
//! columns, so `${orders.rows.0.totl}` is a check error. It also writes `.blok/queries.d.ts`, a
//! row type per query for TypeScript handlers. A query the database cannot describe stays untyped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use blok_domain::schema::{AdditionalProperties, SchemaType};
use blok_domain::{BlokError, Branch, Entry, JsonSchema, NodeContract, Problem, Step, Workflow};
use blok_store_sql::{
    DescribedColumn, DescribedQueries, ScratchDatabase, SqlStore, describe_queries_report,
};
use serde_json::json;

use crate::commands::dev_generation::Generation;
use crate::commands::not_null::{self, not_null_columns};
use crate::workflow_types::ts_type;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Each query's columns (or database error), by its name under `queries/`. `Err` says why nothing
/// was described (a migration the scratch database refused): the check then goes on with untyped
/// rows.
pub(crate) async fn describe_project(
    project_dir: &Path,
    texts: &BTreeMap<String, String>,
    server: Option<&str>,
) -> Result<DescribedQueries, String> {
    let mut described = describe_scratch(project_dir, texts, server).await?;
    not_null::mark(&mut described.columns, texts);
    Ok(described)
}

async fn describe_scratch(
    project_dir: &Path,
    texts: &BTreeMap<String, String>,
    server: Option<&str>,
) -> Result<DescribedQueries, String> {
    let queries = statements(texts);
    if queries.is_empty() {
        return Ok(DescribedQueries::default());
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
    let url = format!("sqlite:{}?mode=rwc&attach=none", file.display());
    let described = migrate_and_describe(project_dir, &url, &queries).await;
    for suffix in ["", "-wal", "-shm"] {
        std::fs::remove_file(format!("{}{suffix}", file.display())).ok();
    }
    described
}

/// Writes `.blok/pages.d.ts` for `blokctl dev`, with the rows of the pages' queries typed as
/// `blokctl check` types them, from the database the server runs on (`dsn`; a scratch one when
/// that is in memory). Rows it cannot describe stay untyped (BLOK-285).
pub(crate) async fn write_dev_page_types(
    project_dir: &Path,
    dsn: Option<&str>,
    generation: &Generation,
) {
    let is_page = |w: &Workflow| w.response.as_ref().is_some_and(|r| r.page.is_some());
    let mut pages = generation.workflows.clone();
    pages.retain(|(_, workflow)| is_page(workflow));
    let mut names = BTreeSet::new();
    for (_, page) in &pages {
        visit(&page.steps, &mut |step| {
            names.extend(step_query_name(step).map(str::to_owned));
        });
    }
    let mut texts = crate::project::load_queries(project_dir).unwrap_or_default();
    texts.retain(|name, _| names.contains(name));
    let described = match dsn {
        Some(url) => describe_queries_report(url, &statements(&texts))
            .await
            .map(|mut found| {
                not_null::mark(&mut found.columns, &texts);
                found
            })
            .map_err(|e| e.message),
        None => describe_project(project_dir, &texts, None).await,
    };
    let mut workflows = generation.workflows.clone();
    let typed = described.map_or(0, |found| type_query_steps(&mut workflows, &found.columns));
    let shapes = if typed == 0 {
        generation.shapes.clone()
    } else {
        let contracts = generation.contracts.iter();
        let contracts = contracts.map(|c| (c.id.clone(), c.clone())).collect();
        let contracts = crate::project::with_system_contracts(&contracts);
        blok_domain::check_workflows(&workflows, &contracts).1
    };
    let _ = crate::workflow_types::write_page_types(project_dir, &workflows, &shapes);
}

/// Each query's statement, its named parameters numbered.
fn statements(texts: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    texts
        .iter()
        .filter_map(|(name, text)| {
            Some((name.clone(), blok_engine::queries::parse(text).ok()?.sql))
        })
        .collect()
}

async fn migrate_and_describe(
    project_dir: &Path,
    url: &str,
    queries: &BTreeMap<String, String>,
) -> Result<DescribedQueries, String> {
    let store = SqlStore::connect(url).await.map_err(|e| e.message)?;
    let applied = crate::commands::migrate::apply(&store, project_dir).await;
    drop(store);
    applied.map_err(|e| e.message)?;
    describe_queries_report(url, queries)
        .await
        .map_err(|e| e.message)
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
    // Every row carries every column, a null one too, so a node that requires it is given it.
    let required = columns.iter().map(|c| c.name.clone()).collect();
    JsonSchema::object(properties, required).closed()
}

/// Gives each step that runs a described query by name, on the project's own database and with
/// no `output` of its own, its rows' schema; returns how many steps it typed.
pub(crate) fn type_query_steps(
    workflows: &mut [(String, Workflow)],
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> usize {
    type_steps(workflows, &|name| {
        let columns = described.get(name)?;
        (!columns.is_empty()).then(|| row_schema(columns))
    })
}

fn type_steps(
    workflows: &mut [(String, Workflow)],
    row_of: &dyn Fn(&str) -> Option<JsonSchema>,
) -> usize {
    let mut typed = 0;
    for (_, workflow) in workflows.iter_mut() {
        visit_mut(&mut workflow.steps, &mut |step| {
            if let Some(schema) = step_rows(step, row_of) {
                step.output = Some(Box::new(schema));
                typed += 1;
            }
        });
    }
    typed
}

fn step_rows(step: &Step, row_of: &dyn Fn(&str) -> Option<JsonSchema>) -> Option<JsonSchema> {
    let write = match step.node.as_str() {
        "db/query@1" => false,
        "db/write@1" | "db/touch@1" => true,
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
    let mut props = BTreeMap::from([("rows".to_owned(), JsonSchema::array(row_of(name)?))]);
    if write {
        props.insert("rowsAffected".to_owned(), JsonSchema::kind("integer"));
    }
    Some(JsonSchema::object(props, vec!["rows".to_owned()]).closed())
}

/// Reads of a field inside a `jsonb` column that may be null (BLOK-741). The database types neither
/// the column nor its fields, so the check itself lets them pass and the run fails on the first
/// null. `workflows` are as loaded, before their query steps were typed. Only Postgres says which
/// column is `jsonb`.
pub(crate) fn null_json_reads(
    mut workflows: Vec<(String, Workflow)>,
    contracts: &BTreeMap<String, NodeContract>,
    queries: &BTreeMap<String, String>,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> Vec<Problem> {
    let texts = statements(queries);
    let mut some = false;
    let mut rows = BTreeMap::new();
    for (name, columns) in described {
        let text = texts.get(name).map_or("", String::as_str);
        let mut row = row_schema(columns);
        for column in columns.iter().filter(|c| may_be_null_json(c, text)) {
            let any = ["object", "array", "string", "number", "boolean", "null"];
            let any = SchemaType::Multiple(any.map(str::to_owned).to_vec());
            let mut schema = JsonSchema::any();
            schema.schema_type = Some(any);
            if let Some(props) = row.properties.as_mut() {
                props.insert(column.name.clone(), schema);
            }
            some = true;
        }
        rows.insert(name.as_str(), (!columns.is_empty()).then_some(row));
    }
    if !some {
        return Vec::new();
    }
    let reads = |workflows: &[(String, Workflow)]| {
        let mut found = blok_domain::find_problems(workflows, contracts).0;
        found.retain(|p| p.code == "may-be-null");
        found
    };
    let mut known = workflows.clone();
    type_query_steps(&mut known, described);
    let known: BTreeSet<String> = reads(&known).iter().map(ToString::to_string).collect();
    type_steps(&mut workflows, &|name| rows.get(name)?.clone());
    let mut found = reads(&workflows);
    found.retain(|p| !known.contains(&p.to_string()));
    found
}

/// Whether `column` of the statement `text` is JSON that may be null. The database says so of a
/// column of a table; an expression that always answers a value is known by its function.
fn may_be_null_json(column: &DescribedColumn, text: &str) -> bool {
    const ALWAYS: [&str; 5] = [
        "coalesce",
        "json_build_array",
        "json_build_object",
        "jsonb_build_array",
        "jsonb_build_object",
    ];
    if column.kind.is_some() || column.nullable == Some(false) {
        return false;
    }
    column.nullable == Some(true)
        || function_of(text, &column.name).is_none_or(|name| !ALWAYS.contains(&name.as_str()))
}

/// The function whose call the column `name` of a statement is: `coalesce` in
/// `coalesce(x, '{}'::jsonb)::jsonb as name`; empty for a subselect in parentheses.
fn function_of(text: &str, name: &str) -> Option<String> {
    let text = text.to_ascii_lowercase().replace('"', "");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let named = format!(" as {}", name.to_ascii_lowercase());
    let ends = |at: usize| {
        !text[at + named.len()..].starts_with(|c: char| c == '_' || c.is_alphanumeric())
    };
    let (at, _) = text.match_indices(&named).find(|(at, _)| ends(*at))?;
    let call = text[..at]
        .trim_end_matches("::jsonb")
        .trim_end_matches("::json");
    let mut open = 0_i32;
    let start = call.char_indices().rev().find_map(|(at, c)| {
        open += i32::from(c == ')') - i32::from(c == '(');
        (open <= 0).then_some(at)
    })?;
    let head = call[..start].trim_end();
    let word = head.rfind(|c: char| c != '_' && !c.is_ascii_alphanumeric());
    Some(head[word.map_or(0, |at| at + 1)..].to_owned())
}

pub(crate) fn step_query_name(step: &Step) -> Option<&str> {
    if !matches!(
        step.node.as_str(),
        "db/query@1" | "db/write@1" | "db/touch@1"
    ) {
        return None;
    }
    step.inputs
        .iter()
        .find(|(key, _)| key.as_str() == "query")
        .and_then(|(_, value)| value.as_str())
        .filter(|name| !name.contains("${"))
}

/// Checks each named query against the migrated scratch database and against any `step.output`
/// row schema: unknown columns in SQL and columns a step's output schema requires (or forbids)
/// fail `blokctl check` (BLOK-216). Queries bound only to an external database (`connect`) are
/// skipped; on SQLite without `--db`, Postgres-only syntax/function errors stay ignored.
pub(crate) fn check_query_steps(
    project_dir: &Path,
    workflows: &[(String, Workflow)],
    report: &DescribedQueries,
    on_postgres: bool,
) -> Vec<String> {
    let mut project_queries = BTreeSet::new();
    let mut external_queries = BTreeSet::new();
    let mut problems = Vec::new();
    for (wf_id, workflow) in workflows {
        visit(&workflow.steps, &mut |step| {
            let Some(name) = step_query_name(step) else {
                return;
            };
            if step.connect.is_empty() {
                project_queries.insert(name.to_owned());
                check_step_output(wf_id, step, name, &report.columns, &mut problems);
            } else {
                external_queries.insert(name.to_owned());
            }
        });
    }
    let (has_migrations, has_pg_ddl) = migration_dialects(project_dir);
    for (name, err) in &report.errors {
        if external_queries.contains(name) && !project_queries.contains(name) {
            continue;
        }
        if on_postgres || sqlite_schema_error(err, has_migrations, has_pg_ddl) {
            problems.push(format!("queries/{name}.sql: {err}"));
        }
    }
    problems
}

fn check_step_output(
    wf_id: &str,
    step: &Step,
    query: &str,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
    problems: &mut Vec<String>,
) {
    let Some(declared) = step.output.as_deref() else {
        return;
    };
    let Some(columns) = described.get(query).filter(|c| !c.is_empty()) else {
        return;
    };
    let Some(row) = declared
        .properties
        .as_ref()
        .and_then(|p| p.get("rows"))
        .and_then(|r| r.items.as_deref())
    else {
        return;
    };
    let returned: BTreeSet<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    if let Some(required) = &row.required {
        let missing: Vec<&str> = required
            .iter()
            .map(String::as_str)
            .filter(|col| !returned.contains(col))
            .collect();
        if !missing.is_empty() {
            problems.push(format!(
                "{wf_id}: step \"{}\": queries/{query}.sql does not return required column(s): {}.",
                step.name,
                missing.join(", ")
            ));
        }
    }
    if matches!(
        row.additional_properties,
        Some(AdditionalProperties::Bool(false))
    ) && let Some(props) = &row.properties
    {
        let extra: Vec<&str> = columns
            .iter()
            .map(|c| c.name.as_str())
            .filter(|col| !props.contains_key(*col))
            .collect();
        if !extra.is_empty() {
            problems.push(format!(
                "{wf_id}: step \"{}\": queries/{query}.sql returns column(s) not allowed by its output schema: {}.",
                step.name,
                extra.join(", ")
            ));
        }
    }
}

fn sqlite_schema_error(err: &str, has_migrations: bool, has_pg_ddl: bool) -> bool {
    err.contains("no such column:")
        || err.contains("has no column named")
        || err.contains("ambiguous column name:")
        || (has_migrations && !has_pg_ddl && err.contains("no such table:"))
}

fn migration_dialects(project_dir: &Path) -> (bool, bool) {
    let Ok(entries) = std::fs::read_dir(project_dir.join("migrations")) else {
        return (false, false);
    };
    let mut any = false;
    let mut pg_ddl = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        {
            continue;
        }
        any = true;
        if name.ends_with(".postgres.sql")
            && let Ok(text) = std::fs::read_to_string(entry.path())
        {
            let upper = text.to_ascii_uppercase();
            if upper.contains("CREATE TABLE") || upper.contains("ALTER TABLE") {
                pg_ddl = true;
            }
        }
    }
    (any, pg_ddl)
}

pub(crate) fn visit(entries: &[Entry], each: &mut impl FnMut(&Step)) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                each(step);
                for nested in [&step.on_error, &step.undo].into_iter().flatten() {
                    visit(nested, each);
                }
            }
            Entry::Parallel { parallel } => visit(parallel, each),
            Entry::Transaction(tx) => visit(&tx.steps, each),
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    match branch {
                        Branch::If { steps, .. } | Branch::Else { steps } => visit(steps, each),
                    }
                }
            }
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

pub(crate) fn visit_mut(entries: &mut [Entry], each: &mut impl FnMut(&mut Step)) {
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
/// nullable column `T | null`, for a TypeScript handler that runs the query's text itself. `texts`
/// are the queries, which may declare a column never null.
pub(crate) fn write_query_types(
    project_dir: &Path,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
    texts: &BTreeMap<String, String>,
) -> Result<(), BlokError> {
    let mut out = String::from(
        "// Written by `blokctl check` from the migrated database (ADR 0046). Do not edit.\n\
         export interface QueryRows {\n",
    );
    for (name, columns) in described {
        let _ = writeln!(out, "  {}: {{", json!(name));
        let declared = declared_in(texts, name);
        for column in columns {
            let ty = match column.kind {
                Some(kind) => ts_type(&json!({ "type": kind })),
                None if declared.contains(column.name.as_str()) => {
                    "NonNullable<unknown>".to_owned()
                }
                None => "unknown".to_owned(),
            };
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
    crate::inside::write(project_dir, ".blok/queries.d.ts", &out)?;
    let rows = rows_json(described, texts);
    crate::inside::write(project_dir, &format!(".blok/{QUERIES_JSON}"), &rows).map(drop)
}

fn declared_in<'a>(texts: &'a BTreeMap<String, String>, name: &str) -> BTreeSet<&'a str> {
    let text = texts.get(name);
    text.map(|text| not_null_columns(text)).unwrap_or_default()
}

/// The file the compiled languages' row types come from (BLOK-215): written by `check`, read at
/// build time, when there is no database. Commit it, so an image builds the same types.
const QUERIES_JSON: &str = "queries.json";

/// `.blok/queries.json`: each query's row as a JSON schema, every column present, a nullable one
/// `[type, "null"]` and one the database cannot type any value, but null when it is declared so.
fn rows_json(
    described: &BTreeMap<String, Vec<DescribedColumn>>,
    texts: &BTreeMap<String, String>,
) -> String {
    let not_null = json!({ "type": ["object", "array", "string", "number", "boolean"] });
    let rows: serde_json::Map<String, serde_json::Value> = described
        .iter()
        .map(|(name, columns)| {
            let declared = declared_in(texts, name);
            let properties: serde_json::Map<String, serde_json::Value> = columns
                .iter()
                .map(|c| {
                    let schema = match (c.kind, c.nullable) {
                        (None, _) if declared.contains(c.name.as_str()) => not_null.clone(),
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

/// How many queries `.blok/queries.json` types, and the project still has, that `described` lacks:
/// writing the files again would lose them (BLOK-402).
pub(crate) fn lost_types(
    project_dir: &Path,
    texts: &BTreeMap<String, String>,
    described: &BTreeMap<String, Vec<DescribedColumn>>,
) -> usize {
    query_rows(project_dir)
        .iter()
        .filter(|(name, _)| texts.contains_key(name) && !described.contains_key(name))
        .count()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn json_column(nullable: Option<bool>) -> DescribedColumn {
        DescribedColumn {
            name: "slot".to_owned(),
            kind: None,
            nullable,
        }
    }

    /// A route that answers `slot.from` of the query `quote`, after `before`.
    fn route(before: &serde_json::Value) -> Vec<(String, Workflow)> {
        let mut steps =
            vec![json!({ "name": "q", "node": "db/query@1", "inputs": { "query": "quote" } })];
        steps.extend(before.as_array().cloned().unwrap_or_default());
        let workflow = json!({ "name": "quote", "version": "1.0.0", "steps": steps,
            "trigger": { "http": { "method": "GET", "path": "/quote" } },
            "result": { "from": "${q.rows.0.slot.from}" } });
        vec![(
            "workflows/quote@1".to_owned(),
            serde_json::from_value(workflow).unwrap(),
        )]
    }

    fn reads(before: &serde_json::Value, sql: &str, nullable: Option<bool>) -> Vec<String> {
        let queries = BTreeMap::from([("quote".to_owned(), sql.to_owned())]);
        let described = BTreeMap::from([("quote".to_owned(), vec![json_column(nullable)])]);
        let contracts = crate::project::with_system_contracts(&BTreeMap::new());
        let found = null_json_reads(route(before), &contracts, &queries, &described);
        found.iter().map(ToString::to_string).collect()
    }

    const SUBSELECT: &str =
        "SELECT (SELECT jsonb_build_object('from', s.a) FROM s WHERE s.id = 1) AS slot";

    #[test]
    fn a_read_inside_a_jsonb_column_that_may_be_null_is_told() {
        let found = reads(&json!([]), SUBSELECT, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("${q.rows.0.slot}, which may be null"),
            "{found:?}"
        );
        assert_eq!(reads(&json!([]), "SELECT slot FROM t", Some(true)).len(), 1);
    }

    #[test]
    fn a_jsonb_column_that_is_there_is_not_told() {
        assert_eq!(
            reads(&json!([]), "SELECT slot FROM t", Some(false)),
            Vec::<String>::new()
        );
        for sql in [
            "SELECT COALESCE(t.slot,\n '{}'::jsonb)::jsonb\n AS \"slot\" FROM t",
            "SELECT 1 AS slots, jsonb_build_object('from', (t.a)) AS slot FROM t",
        ] {
            assert_eq!(reads(&json!([]), sql, None), Vec::<String>::new(), "{sql}");
        }
        let proven = json!([{ "fail": "not_found", "status": 404, "message": "None.",
            "if": "${q.rows.0.slot} == null" }]);
        assert_eq!(reads(&proven, SUBSELECT, None), Vec::<String>::new());
    }

    /// BLOK-747: neither told nor typed as null, whatever the database says of it.
    #[test]
    fn a_jsonb_column_declared_not_null_is_not_told() {
        let sql = "-- blok:not-null slot\nSELECT card(1) AS slot";
        let texts = BTreeMap::from([("quote".to_owned(), sql.to_owned())]);
        let mut described = BTreeMap::from([("quote".to_owned(), vec![json_column(Some(true))])]);
        not_null::mark(&mut described, &texts);
        let contracts = crate::project::with_system_contracts(&BTreeMap::new());
        let found = null_json_reads(route(&json!([])), &contracts, &texts, &described);
        assert!(found.is_empty(), "{found:?}");

        let rows = rows_json(&described, &texts);
        assert!(
            rows.contains("\"boolean\"") && !rows.contains("null"),
            "{rows}"
        );
        assert!(!rows_json(&described, &BTreeMap::new()).contains("\"boolean\""));
    }
}
