//! A blueprint's `resources`: for each entity, the files a CRUD API over it is made of, built
//! from the built-in `db/query@1` and `db/write@1` (no handler of its own): a numbered
//! migration, `queries/<r>/*.sql`, `schemas/<r>.json` and `workflows/v1/<r>/{list,get,create,
//! update,delete}`. Every route needs a signed-in user and only sees the rows that user owns.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::project::cli_io;

/// One entity of a blueprint: `{ "name": "projects", "fields": ["name:string", "notes:string?"] }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub fields: Vec<String>,
}

/// A column: its name, its type and whether a create may leave it out.
pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) optional: bool,
}

/// Columns every resource has, so a field cannot take their names.
const RESERVED: [&str; 4] = ["id", "owner", "created_at", "updated_at"];
pub(crate) const ID_NODE: &str = "id/uuid@1";
/// Rows a list answers per page; the next page comes with `?cursor=`.
pub(crate) const PAGE: u32 = 50;
pub(crate) const SCHEMA_REF: &str = "../../../../.blok/project-workflow.schema.json";

fn invalid(message: String) -> BlokError {
    BlokError::invalid_input(message, "cli.blueprint")
        .with_remediation("A name is lowercase letters, digits and `_`, starting with a letter; a field is `name:string|integer|number|boolean`, `?` at the end when it may be left out.")
}

/// A SQL identifier and a route segment at once.
fn plain_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 48
}

pub(crate) fn parse_fields(resource: &Resource) -> Result<Vec<Field>, BlokError> {
    if !plain_name(&resource.name) {
        return Err(invalid(format!(
            "Resource \"{}\" is not a plain name.",
            resource.name
        )));
    }
    if resource.fields.is_empty() {
        return Err(invalid(format!(
            "Resource \"{}\" has no fields.",
            resource.name
        )));
    }
    let mut fields: Vec<Field> = Vec::new();
    for raw in &resource.fields {
        let (name, kind) = raw.split_once(':').unwrap_or((raw, ""));
        let optional = kind.ends_with('?');
        let kind = match kind.trim_end_matches('?') {
            "string" => "string",
            "integer" => "integer",
            "number" => "number",
            "boolean" => "boolean",
            _ => {
                return Err(invalid(format!(
                    "Field \"{raw}\" of {} has no known type.",
                    resource.name
                )));
            }
        };
        let taken = RESERVED.contains(&name) || fields.iter().any(|f| f.name == name);
        if !plain_name(name) || taken {
            return Err(invalid(format!(
                "Field \"{raw}\" of {}: the name is not plain, is used twice, or is one of {}.",
                resource.name,
                RESERVED.join(", ")
            )));
        }
        fields.push(Field {
            name: name.to_owned(),
            kind,
            optional,
        });
    }
    Ok(fields)
}

/// Refuses a resource whose name or fields cannot be served.
pub fn validate_resources(resources: &[Resource]) -> Result<(), BlokError> {
    let mut seen = Vec::new();
    for resource in resources {
        parse_fields(resource)?;
        if seen.contains(&&resource.name) {
            return Err(invalid(format!(
                "Resource \"{}\" is listed twice.",
                resource.name
            )));
        }
        seen.push(&resource.name);
    }
    Ok(())
}

/// Writes every resource's files; refuses before writing anything when one would land on a file
/// the app already has.
pub fn write_resources(
    project_dir: &Path,
    blueprint: &str,
    resources: &[Resource],
) -> Result<String, BlokError> {
    let next = crate::commands::migrate::load(project_dir)?
        .last()
        .map_or(1, |m| m.version + 1);
    let mut files: Vec<(String, String)> = Vec::new();
    for (resource, migration) in resources.iter().zip(next..) {
        let fields = parse_fields(resource)?;
        files.extend(resource_files(
            &resource.name,
            &fields,
            blueprint,
            migration,
        ));
    }
    if let Some((taken, _)) = files.iter().find(|(rel, _)| project_dir.join(rel).exists()) {
        return Err(BlokError::invalid_input(
            format!("{taken} already exists: rename the resource, or remove the file."),
            "cli.blueprint",
        ));
    }
    for (rel, text) in &files {
        let path = project_dir.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| cli_io("create resource folder", &e))?;
        }
        std::fs::write(&path, text).map_err(|e| cli_io("write resource file", &e))?;
    }
    let mut out = String::new();
    for resource in resources {
        let r = &resource.name;
        let _ = writeln!(
            out,
            "Resource {r}: GET/POST /{r}, GET/PATCH/DELETE /{r}/:id (workflows/v1/{r}/, queries/{r}/, schemas/{r}.json)."
        );
    }
    Ok(out)
}

fn resource_files(
    r: &str,
    fields: &[Field],
    blueprint: &str,
    migration: i64,
) -> Vec<(String, String)> {
    let mut files = vec![
        (
            format!("migrations/{migration:04}_create_{r}.sql"),
            migration_sql(r, fields, blueprint),
        ),
        (format!("schemas/{r}.json"), pretty(&row_schema(fields))),
    ];
    for (name, sql) in queries(r, fields) {
        files.push((format!("queries/{r}/{name}.sql"), sql));
    }
    for (name, workflow) in workflows(r, fields, blueprint) {
        files.push((format!("workflows/v1/{r}/{name}/{name}.json"), workflow));
    }
    files
}

fn pretty(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_default();
    format!("{text}\n")
}

fn sql_type(kind: &str) -> &'static str {
    match kind {
        "integer" => "BIGINT",
        "number" => "DOUBLE PRECISION",
        // SQLite hands a BOOLEAN column to sqlx's `Any` driver as a type it cannot read, so a
        // boolean is kept as 0 or 1 on both databases.
        "boolean" => "INTEGER",
        _ => "TEXT",
    }
}

/// Portable between `SQLite` (dev) and Postgres (serve): no dialect types, ids made by
/// `id/uuid@1` (version 7, so they sort by creation).
fn migration_sql(r: &str, fields: &[Field], blueprint: &str) -> String {
    let mut sql = format!(
        "-- The {r} resource, from blueprint {blueprint}: rows each signed-in user owns.\nCREATE TABLE {r} (\n  id TEXT PRIMARY KEY,\n  owner TEXT NOT NULL,\n"
    );
    for f in fields {
        let null = if f.optional { "" } else { " NOT NULL" };
        let _ = writeln!(sql, "  {} {}{null},", f.name, sql_type(f.kind));
    }
    sql.push_str("  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,\n  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP\n);\n");
    let _ = writeln!(sql, "CREATE INDEX {r}_owner_id ON {r} (owner, id);");
    sql
}

fn columns(fields: &[Field]) -> String {
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    format!("id, {}, created_at, updated_at", names.join(", "))
}

/// A field's parameter: a boolean sent as true or false goes in as 1 or 0 (Postgres binds it as a
/// boolean).
fn param(f: &Field) -> String {
    match f.kind {
        "boolean" => format!("CAST(:{} AS INTEGER)", f.name),
        _ => format!(":{}", f.name),
    }
}

/// `queries/<r>/save.sql`: what an edit form saves. The form sends every field, so each one is
/// set as sent, a `null` (an input left empty) included; the API's `update` keeps a field it is
/// not sent instead.
pub(crate) fn save_query(r: &str, fields: &[Field]) -> (String, String) {
    let sets: Vec<String> = fields
        .iter()
        .map(|f| format!("{} = {}", f.name, param(f)))
        .collect();
    let sql = format!(
        "UPDATE {r}\nSET {}, updated_at = CURRENT_TIMESTAMP\nWHERE id = :id AND owner = :owner\nRETURNING {}\n",
        sets.join(", "),
        columns(fields)
    );
    (format!("queries/{r}/save.sql"), sql)
}

fn queries(r: &str, fields: &[Field]) -> Vec<(&'static str, String)> {
    let cols = columns(fields);
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    let params: Vec<String> = fields.iter().map(param).collect();
    let sets: Vec<String> = fields
        .iter()
        .map(|f| format!("{} = COALESCE({}, {})", f.name, param(f), f.name))
        .collect();
    let mine = "WHERE id = :id AND owner = :owner";
    vec![
        (
            "list",
            format!(
                "SELECT {cols}\nFROM {r}\nWHERE owner = :owner AND (:after IS NULL OR id < :after)\nORDER BY id DESC\nLIMIT {}\n",
                PAGE + 1
            ),
        ),
        ("get", format!("SELECT {cols}\nFROM {r}\n{mine}\n")),
        (
            "create",
            format!(
                "INSERT INTO {r} (id, owner, {})\nVALUES (:id, :owner, {})\nRETURNING {cols}\n",
                names.join(", "),
                params.join(", ")
            ),
        ),
        (
            "update",
            format!(
                "UPDATE {r}\nSET {}, updated_at = CURRENT_TIMESTAMP\n{mine}\nRETURNING {cols}\n",
                sets.join(", ")
            ),
        ),
        ("delete", format!("DELETE FROM {r}\n{mine}\n")),
    ]
}

/// One row as the routes answer it; a boolean reads back as 0 or 1.
fn row_schema(fields: &[Field]) -> Value {
    let text = json!({ "type": "string" });
    let mut props = Map::new();
    props.insert("id".into(), text.clone());
    let mut required = vec![json!("id")];
    for f in fields {
        let (kind, boolean) = match f.kind {
            "boolean" => (json!("integer"), true),
            kind => (json!(kind), false),
        };
        let kind = if f.optional { nullable(&kind) } else { kind };
        let mut prop = json!({ "type": kind });
        if boolean {
            prop["minimum"] = json!(0);
            prop["maximum"] = json!(1);
        }
        props.insert(f.name.clone(), prop);
        required.push(json!(f.name));
    }
    for stamp in ["created_at", "updated_at"] {
        props.insert(stamp.into(), text.clone());
        required.push(json!(stamp));
    }
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

/// The JSON body a create (every field it may not leave out required) or an update (any field,
/// none required) accepts: a field it does not list, or of another type, answers 400
/// `invalid_request` before the row is touched.
fn body_schema(fields: &[Field], create: bool) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for f in fields {
        let kind = json!(f.kind);
        let kind = if f.optional || !create {
            nullable(&kind)
        } else {
            kind
        };
        let mut prop = json!({ "type": kind });
        if f.kind == "string" && create && !f.optional {
            prop["minLength"] = json!(1);
        }
        props.insert(f.name.clone(), prop);
        if create && !f.optional {
            required.push(json!(f.name));
        }
    }
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

fn nullable(kind: &Value) -> Value {
    json!([kind, "null"])
}

pub(crate) fn rows_output(r: &str) -> Value {
    let row = format!("../../../../schemas/{r}.json");
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["rows"],
        "properties": { "rows": { "type": "array", "items": { "$ref": row } } }
    })
}

fn http(method: &str, path: &str, status: Option<u16>, errors: Value) -> Value {
    let mut trigger = json!({ "method": method, "path": path, "auth": { "mode": "required" } });
    if let Some(status) = status {
        trigger["status"] = json!(status);
    }
    if errors.as_object().is_some_and(|e| !e.is_empty()) {
        trigger["errors"] = errors;
    }
    json!({ "http": trigger })
}

/// A workflow file, its keys in the order people read them.
#[derive(Serialize)]
struct WorkflowFile {
    #[serde(rename = "$schema")]
    schema: &'static str,
    name: String,
    description: String,
    version: &'static str,
    trigger: Value,
    steps: Vec<Value>,
    result: Value,
}

/// A step on `queries/<r>/<query>.sql`; one that returns rows is typed by `schemas/<r>.json`.
pub(crate) fn sql_step(
    r: &str,
    name: &str,
    node: &str,
    query: &str,
    params: &Value,
    expect: bool,
) -> Value {
    let mut inputs = json!({ "query": format!("{r}/{query}"), "params": params });
    let mut step = json!({ "name": name, "node": node });
    if expect {
        inputs["expect"] = json!(1);
        step["onError"] = json!([{
            "fail": "not_found",
            "message": format!("None of your {r} has this id."),
            "if": "${error.code} == 'sql_expect_failed'"
        }]);
    }
    step["inputs"] = inputs;
    if query != "delete" {
        let mut output = rows_output(r);
        if node == "db/write@1" {
            output["properties"]["rowsAffected"] = json!({ "type": "integer" });
            output["required"] = json!(["rows", "rowsAffected"]);
        }
        step["output"] = output;
    }
    step
}

/// `{field: ${request.body.field}, ..}` plus `extra`.
pub(crate) fn body_params(fields: &[Field], extra: [(&str, &str); 2]) -> Value {
    let mut params: Map<String, Value> = fields
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                json!(format!("${{request.body.{}}}", f.name)),
            )
        })
        .collect();
    for (key, value) in extra {
        params.insert(key.to_owned(), json!(value));
    }
    Value::Object(params)
}

/// `(file name, what it does, trigger, steps, result)` of each route.
type Route = (&'static str, &'static str, Value, Vec<Value>, Value);

pub(crate) const OWNER: &str = "${auth.subject}";
pub(crate) const ID: &str = "${request.params.id}";
pub(crate) const ROW: &str = "${row.rows.0}";

/// What a write can fail with; `missing` adds a row that is not there, or not the user's.
pub(crate) fn errors(missing: bool) -> Value {
    let mut errors = json!({ "sql_constraint_failed": 400, "sql_invalid_value": 400 });
    if missing {
        errors["not_found"] = json!(404);
        errors["sql_expect_failed"] = json!(404);
    }
    errors
}

/// A create also fails when the system's random source does (`id/uuid@1`): try again later.
pub(crate) fn created_errors() -> Value {
    let mut errors = errors(false);
    errors["random_unavailable"] = json!(503);
    errors
}

fn routes(r: &str, fields: &[Field]) -> Vec<Route> {
    let (all, each) = (format!("/{r}"), format!("/{r}/:id"));
    let one = json!({ "id": ID, "owner": OWNER });
    let mine = json!({ "owner": OWNER, "after": "${cursor.after}" });
    let list = sql_step(r, "list", "db/query@1", "list", &mine, false);
    let cursor = json!({ "name": "cursor", "node": "data/cursor@1",
        "inputs": { "cursor": "${request.query.cursor}" } });
    let page = json!({ "name": "page", "node": "data/page@1",
        "inputs": { "rows": "${list.rows}", "limit": PAGE, "cursorField": "id" } });
    let query = json!({ "type": "object", "additionalProperties": false,
        "properties": { "cursor": { "type": "string" } } });
    let mut list_trigger = http(
        "GET",
        &all,
        None,
        json!({ "invalid_cursor": 400, "cursor_field_missing": 500 }),
    );
    list_trigger["http"]["query"] = query;
    let get = sql_step(r, "row", "db/query@1", "get", &one, true);
    let mut out: Vec<Route> = vec![
        (
            "list",
            "Lists, newest first and a page at a time, the signed-in user's",
            list_trigger,
            vec![cursor, list, page],
            json!("${page}"),
        ),
        (
            "get",
            "Reads one of the signed-in user's",
            http("GET", &each, None, errors(true)),
            vec![get],
            json!(ROW),
        ),
    ];
    out.extend(write_routes(r, fields, &all, &each));
    out
}

fn write_routes(r: &str, fields: &[Field], all: &str, each: &str) -> Vec<Route> {
    // Version 7 ids sort by creation, so a list pages on `id` alone.
    let new_id = json!({ "name": "id", "node": ID_NODE, "inputs": { "version": 7 } });
    let create = body_params(fields, [("id", "${id.id}"), ("owner", OWNER)]);
    let update = body_params(fields, [("id", ID), ("owner", OWNER)]);
    let one = json!({ "id": ID, "owner": OWNER });
    let mut create_trigger = http("POST", all, Some(201), created_errors());
    create_trigger["http"]["body"] = body_schema(fields, true);
    let mut update_trigger = http("PATCH", each, None, errors(true));
    update_trigger["http"]["body"] = body_schema(fields, false);
    vec![
        (
            "create",
            "Creates one of the signed-in user's",
            create_trigger,
            vec![
                new_id,
                sql_step(r, "row", "db/write@1", "create", &create, false),
            ],
            json!(ROW),
        ),
        (
            "update",
            "Changes the fields sent of one of the signed-in user's",
            update_trigger,
            vec![sql_step(r, "row", "db/write@1", "update", &update, true)],
            json!(ROW),
        ),
        (
            "delete",
            "Deletes one of the signed-in user's",
            http("DELETE", each, None, errors(true)),
            vec![sql_step(r, "row", "db/write@1", "delete", &one, true)],
            json!({ "deleted": true, "id": ID }),
        ),
    ]
}

fn workflows(r: &str, fields: &[Field], blueprint: &str) -> Vec<(&'static str, String)> {
    routes(r, fields)
        .into_iter()
        .map(|(name, what, trigger, steps, result)| {
            let file = WorkflowFile {
                schema: SCHEMA_REF,
                name: format!("{}{}", pascal(r), pascal(name)),
                description: format!("{what} {r} (blueprint {blueprint})."),
                version: "1.0.0",
                trigger,
                steps,
                result,
            };
            let text = serde_json::to_string_pretty(&file).unwrap_or_default();
            (name, format!("{text}\n"))
        })
        .collect()
}

pub(crate) fn pascal(name: &str) -> String {
    name.split('_')
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}
