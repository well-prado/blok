//! The v1 schema of a node's `<name>.test.json`, the file `blokctl test` runs.

use serde_json::{Value, json};

use super::{closed, document, map_of, schema_key, string, user_schema};

/// The v1 node test schema.
pub fn node_test_v1() -> Value {
    let mut doc = document(
        "node-test",
        "BLOK node test (<name>.test.json), schema v1",
        "A node's own tests, beside its contract: blokctl test calls the node in its language's \
         worker, on a fresh SQLite with the project's migrations applied, with only the \
         connections this file lends it.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("additionalProperties".to_owned(), json!(false));
    doc.insert(
        "properties".to_owned(),
        json!({
            "$schema": schema_key(),
            "node": string("The node under test (domain/name@1); the contract beside the file when absent."),
            "connections": connections("Fake connections, by the handle the contract's connections names: handle to its fields."),
            "setup": statements("Statements run once on the file's fresh database, after the migrations."),
            "cases": { "type": "array", "items": case(), "description": "The cases, run in order on the same database." },
            "generate": user_schema("The schema blokctl test --properties generates inputs from, narrower than the contract's input (realistic amounts, a few payees), so most calls reach an output (ADR 0040)."),
            "balance": closed(
                "Makes the generated lines of a list add up to zero per group (a posting's entries per currency), so a double-entry node's properties are checked on postings (ADR 0040).",
                json!({
                    "list": string("The input field holding the lines."),
                    "amount": string("The integer field of each line that must add up to zero."),
                    "by": string("The field that groups the lines; each group adds up to zero on its own (none: one group).")
                }),
                &["list", "amount"],
            ),
            "now": string("The instant every call takes as now (ctx.now, the standard library's clock), an RFC 3339 time: a node that reads the time gets the same answer every run."),
            "http": {
                "type": "array",
                "items": fake_response(),
                "description": "Answers of a fake HTTP service blokctl test serves on a loopback port for this file's cases and properties; every {{http}} in the file (connections, setup, inputs, the answers) is its base URL, so a node that calls an outside service reaches an output. A request no entry matches gets 404."
            }
        }),
    );
    Value::Object(doc)
}

fn fake_response() -> Value {
    closed(
        "One answer: a request with this method and path gets this status and JSON body.",
        json!({
            "method": string("GET, POST, ...; any method when absent."),
            "path": string("The path, without the query string (/token)."),
            "status": { "type": "integer", "minimum": 100, "maximum": 599, "description": "200 when absent." },
            "body": { "description": "The JSON body." }
        }),
        &["path"],
    )
}

fn connections(description: &str) -> Value {
    map_of(
        map_of(json!({ "type": "string" }), "Field name to a fake value."),
        description,
    )
}

fn statements(description: &str) -> Value {
    let statement = closed(
        "One parameterized statement ($1, $2, ... placeholders).",
        json!({
            "sql": string("The statement."),
            "params": { "type": "array", "description": "Its parameters, in order." },
            "on": { "enum": ["sqlite", "postgres"], "description": "Runs only on that database, for a statement the other does not take (a trigger). `blokctl test` uses SQLite, `--db` Postgres." },
            "expect": closed(
                "The rows the statement must touch, or the setup fails.",
                json!({ "rows": { "type": "integer", "minimum": 0 } }),
                &["rows"],
            )
        }),
        &["sql"],
    );
    json!({ "type": "array", "items": statement, "description": description })
}

fn case() -> Value {
    closed(
        "One case: the input, and what the node must answer.",
        json!({
            "name": string("The case's name, shown when it fails."),
            "input": { "description": "The node's input." },
            "connections": connections("Replaces the file's connection of the same handle for this case."),
            "setup": statements("Statements run just before this case, after the cases above it."),
            "now": string("Replaces the file's now for this case."),
            "cursor": { "description": "The ctx.cursor a stream's source starts from (null when absent)." },
            "expect": expectation()
        }),
        &["name"],
    )
}

fn expectation() -> Value {
    let check = closed(
        "A query run after the case, and the rows it must return.",
        json!({
            "sql": string("The query."),
            "params": { "type": "array", "description": "Its parameters, in order." },
            "rows": { "type": "array", "description": "The rows, in order, each matched as a subset (a row may hold more columns)." }
        }),
        &["sql", "rows"],
    );
    closed(
        "What the case expects: an output or a declared error, and the rows queries read afterwards.",
        json!({
            "output": { "description": "The output, matched as a subset: objects may hold more keys; arrays and scalars must be equal." },
            "error": string("A code the contract declares: the call must fail with it."),
            "sql": { "type": "array", "items": check, "description": "Queries run after the case." },
            "delivered": { "type": "array", "description": "What a stream's source handed to ctx.deliver, in order, each message matched as a subset." },
            "written": { "type": "array", "description": "The pieces the node handed ctx.write while it worked, in order, each matched as a subset ([] for none). Only a case with it has a caller that listens; in any other ctx.write is not there." }
        }),
        &[],
    )
}
