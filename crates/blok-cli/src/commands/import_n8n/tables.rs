//! n8n's data tables: each becomes a table of the project's database, made by a migration, and a
//! step on it one handler over `files/tables.mjs`, which reads the columns from a file of the app.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Map, Value, json};

use super::export::{Node, Workflow, slug};
use super::js::{Js, literal, wrap};
use super::made::{Arg, Code, Made, Shape};
use super::{Files, Translated, fail};
use crate::commands::migrate::next_migration;

const FILE: &str = include_str!("files/tables.mjs");
const COLUMNS: &str = "nodes/v1/n8n/tables/columns.mjs";
const BEFORE: &str = "export const tables = ";
/// What n8n gives every table.
const OWN: &[&str] = &["id", "createdAt", "updatedAt"];

/// A data table as one step names it.
#[derive(Debug, Clone, Default)]
pub(super) struct Table {
    /// Its name in the database.
    pub name: String,
    /// The name it had, for a person.
    pub was: String,
    /// Column and type, in order; no type when the export does not say.
    pub columns: Vec<(String, Option<String>)>,
    /// Its rows take whatever fields the items have, and the export does not list them.
    pub open: bool,
}

/// A step picks a table by an id, which only some of them give a name for.
pub(super) fn name_them(all: &mut [Workflow]) {
    let mut nodes = all.iter_mut().flat_map(|wf| &mut wf.nodes);
    let of = |n: &&mut Node| n.kind == "dataTable";
    let mut nodes: Vec<&mut Node> = nodes.by_ref().filter(of).collect();
    let known: BTreeMap<String, Value> = nodes
        .iter()
        .filter_map(|n| {
            let name = n.param("dataTableId.cachedResultName");
            Some((
                n.word("dataTableId.value").to_owned(),
                name.as_str()?.into(),
            ))
        })
        .collect();
    for node in &mut nodes {
        let named = known.get(node.word("dataTableId.value")).cloned();
        if let (Some(name), Some(picked)) = (named, node.params["dataTableId"].as_object_mut()) {
            picked.insert("cachedResultName".to_owned(), name);
        }
    }
}

pub(super) fn translate(node: &Node) -> Result<Made, String> {
    let does = match node.word("operation") {
        "" => "insert",
        other => other,
    };
    if node.word("resource") == "table" {
        return create(node, does);
    }
    let known = [
        "insert",
        "get",
        "rowExists",
        "rowNotExists",
        "deleteRows",
        "update",
        "upsert",
    ];
    if !known.contains(&does) {
        return Err(format!("the operation \"{does}\" of a data table"));
    }
    if node.is_on("options.dryRun") {
        return Err("a dry run on a data table".to_owned());
    }
    let table = table(node, &picked(node)?);
    let mut js = Js::default();
    let how = [
        Some(format!("does: {}", literal(does))),
        Some(format!("table: {}", literal(&table.name))),
        node.is_on("options.optimizeBulk")
            .then(|| "bulk: true".to_owned()),
    ];
    let how: Vec<String> = how.into_iter().flatten().collect();
    let asked = asked(node, does, &mut js);
    let args = vec![Arg::Plain(wrap("{ ", &how, " }")), Arg::Scoped(asked)];
    let mut code = Code::new("table", args, js);
    code.option("zone", "undefined");
    code.errors = vec![
        "sql_constraint_failed",
        "sql_invalid_value",
        "store_sql_error",
    ];
    let reads = matches!(does, "get" | "rowExists" | "rowNotExists");
    code.database = Some(if reads { "db.read" } else { "db" });
    code.outputs = vec!["items".to_owned()];
    Ok(Made {
        outputs: code.outputs.clone(),
        shape: Shape::Step(Box::new(code)),
        became: format!("the table `{}` of the project's database", table.name),
        table: Some(table),
        ..Made::default()
    })
}

/// The migration makes the table before any run: the step has nothing left to do.
fn create(node: &Node, does: &str) -> Result<Made, String> {
    let name = node.word("tableName");
    if does != "create" || name.is_empty() || name.contains("{{") {
        return Err(format!("the operation \"{does}\" on a whole data table"));
    }
    let table = table(node, name.trim_start_matches('='));
    let mut js = Js::default();
    let given = json!({ "id": table.name, "name": name.trim_start_matches('=') });
    let given = js.value(&json!([given]));
    let code = Code::new(
        "code",
        vec![
            Arg::Plain("false".to_owned()),
            Arg::Block(format!("  return {given};")),
        ],
        js,
    );
    Ok(Made {
        outputs: vec!["items".to_owned()],
        shape: Shape::Step(Box::new(code)),
        became: format!("a migration makes the table `{}`", table.name),
        table: Some(table),
        ..Made::default()
    })
}

/// The table a step names.
fn picked(node: &Node) -> Result<String, String> {
    let given = node.param("dataTableId");
    let cached = given["cachedResultName"].as_str().unwrap_or("");
    let value = given["value"].as_str().or(given.as_str()).unwrap_or("");
    let value = value.trim_start_matches('=').trim();
    if value.contains("{{") {
        return Err("the data table is chosen when the step runs: name it".to_owned());
    }
    match (cached, value) {
        ("", "") => Err("no data table was chosen".to_owned()),
        ("", value) => Ok(value.to_owned()),
        (cached, _) => Ok(cached.to_owned()),
    }
}

fn table(node: &Node, was: &str) -> Table {
    let mut out = Table {
        name: format!("n8n_{}", slug(was, "table").replace('-', "_")),
        was: was.to_owned(),
        ..Table::default()
    };
    let list = |path: &str| node.param(path).as_array().into_iter().flatten();
    for (names, path) in [("name", "columns.column"), ("id", "columns.schema")] {
        for one in list(path) {
            let kind = match one["type"].as_str() {
                Some("dateTime" | "date") => "date",
                Some(kind @ ("number" | "boolean")) => kind,
                _ => "string",
            };
            out.add(one[names].as_str().unwrap_or(""), Some(kind));
        }
    }
    out.open = node.word("columns.mappingMode") == "autoMapInputData" && out.columns.is_empty();
    for (name, value) in node
        .param("columns.value")
        .as_object()
        .into_iter()
        .flatten()
    {
        out.add(name, literal_kind(value));
    }
    for one in list("filters.conditions") {
        out.add(
            one["keyName"].as_str().unwrap_or(""),
            literal_kind(&one["keyValue"]),
        );
    }
    if node.is_on("orderBy") {
        out.add(node.word("orderByColumn"), None);
    }
    out
}

/// What a value that is not a text says of its column.
fn literal_kind(value: &Value) -> Option<&'static str> {
    match value {
        Value::Number(_) => Some("number"),
        Value::Bool(_) => Some("boolean"),
        _ => None,
    }
}

impl Table {
    fn add(&mut self, name: &str, kind: Option<&str>) {
        if name.is_empty() || OWN.contains(&name) {
            return;
        }
        let kind = kind.map(str::to_owned);
        match self.columns.iter_mut().find(|(known, _)| known == name) {
            Some((_, known)) => *known = known.take().or(kind),
            None => self.columns.push((name.to_owned(), kind)),
        }
    }
}

/// What a step asks of the table for an item, as JavaScript.
fn asked(node: &Node, does: &str, js: &mut Js) -> String {
    let mut parts = Vec::new();
    let conditions = node.param("filters.conditions").as_array();
    let conditions: Vec<String> = conditions
        .into_iter()
        .flatten()
        .map(|one| {
            let word = |name: &str, other: &str| literal(one[name].as_str().unwrap_or(other));
            let mut all = vec![word("keyName", "id"), word("condition", "eq")];
            if !one["keyValue"].is_null() {
                all.push(js.value(&one["keyValue"]));
            }
            format!("[{}]", all.join(", "))
        })
        .collect();
    if !conditions.is_empty() && does != "insert" {
        parts.push(format!("where: {}", wrap("[", &conditions, "]")));
        if conditions.len() > 1 && node.word("matchType") != "allConditions" {
            parts.push("any: true".to_owned());
        }
    }
    if matches!(does, "insert" | "update" | "upsert") {
        if node.word("columns.mappingMode") == "autoMapInputData" {
            parts.push("auto: true".to_owned());
        } else {
            let empty = Value::Object(Map::new());
            let given = Some(node.param("columns.value")).filter(|v| v.is_object());
            parts.push(format!("values: {}", js.value(given.unwrap_or(&empty))));
        }
    }
    if does == "get" {
        if node.is_on("orderBy") {
            let by = Some(node.word("orderByColumn")).filter(|c| !c.is_empty());
            parts.push(format!("orderBy: {}", literal(by.unwrap_or("createdAt"))));
            parts.push(format!(
                "direction: {}",
                literal(match node.word("orderByDirection") {
                    "ASC" => "ASC",
                    _ => "DESC",
                })
            ));
        }
        if !node.is_on("returnAll") {
            let limit = node.param("limit");
            let limit = if limit.is_null() { &json!(50) } else { limit };
            parts.push(format!("limit: {}", js.value(limit)));
        }
    }
    wrap("{ ", &parts, " }")
}

/// The tables of an import, each with every column a step of it names.
pub(super) fn gather(done: &mut [Translated]) -> Vec<Table> {
    let mut all: Vec<Table> = Vec::new();
    let used = |one: &Translated| -> Vec<Table> {
        let placed = one.out.placed.iter();
        placed
            .filter_map(|at| one.made[*at].table.clone())
            .collect()
    };
    for table in done.iter().flat_map(used) {
        let Some(known) = all.iter_mut().find(|t| t.name == table.name) else {
            all.push(table);
            continue;
        };
        known.open |= table.open;
        for (name, kind) in &table.columns {
            known.add(name, kind.as_deref());
        }
    }
    for made in done.iter_mut().flat_map(|one| &mut one.made) {
        let table = made.table.as_ref().map(|t| t.name.clone());
        let table = table.and_then(|name| all.iter().find(|t| t.name == name));
        if let Some(note) = table.and_then(Table::doubt) {
            made.review.push(note);
        }
    }
    all
}

impl Table {
    /// What the export leaves unsaid of its columns.
    fn doubt(&self) -> Option<String> {
        let unsaid = self.columns.iter().filter(|(_, kind)| kind.is_none());
        let unsaid: Vec<&str> = unsaid.map(|(name, _)| name.as_str()).collect();
        let mut out = Vec::new();
        if !unsaid.is_empty() {
            out.push(format!(
                "the export does not say what these columns hold, so they hold text: {}",
                unsaid.join(", ")
            ));
        }
        if self.open && self.columns.iter().all(|(_, kind)| kind.is_none()) {
            out.push(
                "the export does not list the table's columns: add the ones the items have"
                    .to_owned(),
            );
        }
        (!out.is_empty()).then(|| {
            format!(
                "{} (in the migration, before it runs, and in {COLUMNS})",
                out.join("; ")
            )
        })
    }
}

/// Writes the migration of the tables that are new, or of the columns that are, and the list of
/// them the steps read.
pub(super) fn write(files: &Files<'_>, dir: &Path, all: &[Table]) -> Result<(), BlokError> {
    if all.is_empty() {
        return Ok(());
    }
    files.module(
        "tables",
        "tables.mjs",
        FILE,
        &json!({
            "id": "n8n/tables@1",
            "description": "n8n's data tables on the project's database.",
            "uses": { "modules": ["n8n/lib@1"] }
        }),
    )?;
    let mut known = known(dir)?;
    let (mut lite, mut postgres) = (String::new(), String::new());
    for table in all {
        let had = known.entry(table.name.clone()).or_insert(Value::Null);
        let new: Vec<(&str, &str)> = table
            .columns
            .iter()
            .filter(|(name, _)| had.get(name).is_none())
            .map(|(name, kind)| (name.as_str(), kind.as_deref().unwrap_or("string")))
            .collect();
        for (out, is_lite) in [(&mut lite, true), (&mut postgres, false)] {
            if had.is_null() {
                out.push_str(&create_table(table, &new, is_lite));
            } else {
                for (name, kind) in &new {
                    let _ = writeln!(
                        out,
                        "ALTER TABLE {} ADD COLUMN {} {};",
                        quoted(&table.name),
                        quoted(name),
                        sql_type(kind, is_lite)
                    );
                }
            }
        }
        if had.is_null() {
            *had = json!({});
        }
        for (name, kind) in new {
            had[name] = json!(kind);
        }
    }
    if lite.is_empty() {
        return Ok(());
    }
    let mut list = String::new();
    super::pretty(&Value::Object(known), 0, &mut list);
    files.write(
        COLUMNS,
        &format!(
            "// The columns of each data table and what they hold: string, number, boolean or date. A\n// column added by a migration goes here too.\n{BEFORE}{list};\n"
        ),
    )?;
    for (body, database) in [(lite, "sqlite"), (postgres, "postgres")] {
        let name = next_migration(dir, "n8n_tables")?;
        files.write(&format!("migrations/{name}.{database}.sql"), &body)?;
    }
    Ok(())
}

/// The tables of an import before this one.
fn known(dir: &Path) -> Result<Map<String, Value>, BlokError> {
    let Ok(text) = std::fs::read_to_string(dir.join(COLUMNS)) else {
        return Ok(Map::new());
    };
    let list = text.split_once(BEFORE).map_or("", |(_, list)| list);
    serde_json::from_str(list.trim().trim_end_matches(';')).map_err(|e| {
        fail(
            "import_unreadable",
            format!("{COLUMNS} does not hold the tables as JSON any more ({e})"),
        )
    })
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn sql_type(kind: &str, lite: bool) -> &'static str {
    match kind {
        "number" => "DOUBLE PRECISION",
        "boolean" => "BOOLEAN",
        "date" if !lite => "TIMESTAMPTZ",
        _ => "TEXT",
    }
}

fn create_table(table: &Table, columns: &[(&str, &str)], lite: bool) -> String {
    let id = if lite {
        "INTEGER PRIMARY KEY AUTOINCREMENT"
    } else {
        "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"
    };
    let date = sql_type("date", lite);
    let mut lines = vec![format!("  \"id\" {id}")];
    let mut seen = BTreeSet::new();
    for (name, kind) in columns.iter().filter(|(name, _)| seen.insert(*name)) {
        lines.push(format!("  {} {}", quoted(name), sql_type(kind, lite)));
    }
    lines.push(format!("  \"createdAt\" {date} NOT NULL"));
    lines.push(format!("  \"updatedAt\" {date} NOT NULL"));
    let was = table.was.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "-- The data table \"{was}\" of n8n. Its rows stay there: bring them with an INSERT here.\nCREATE TABLE {} (\n{}\n);\n",
        quoted(&table.name),
        lines.join(",\n")
    )
}
