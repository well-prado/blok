//! The connections and connected accounts an app declares, as `blokctl cloud deploy` tells the
//! panel (BLOK-471). The panel lists the same from a GitHub checkout, by the same rules.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The built-in nodes a step gives a `sql` connection with `"connect": { "db": "<name>" }` (ADR 0032).
const SQL_NODES: [&str; 2] = ["db/query@1", "db/write@1"];

/// One connection by name, from every node that uses it.
struct Declared {
    provider: String,
    /// True only while every node that uses it can do without it.
    optional: bool,
    nodes: BTreeSet<String>,
    /// The fields to ask for, when the provider alone does not say.
    fields: Option<&'static [&'static str]>,
}

type ByName = BTreeMap<String, Declared>;

/// The `connections` and `accounts` of the deploy's detection: what the person must fill in the panel.
pub(super) fn declared(dir: &Path, project: &crate::project::LoadedProject) -> (Value, Value) {
    let mut found = node_connections(project);
    for (_, workflow) in &project.workflows {
        if let Ok(steps) = serde_json::to_value(workflow) {
            sql_connections(&steps, &mut found);
        }
    }
    let config: Value = std::fs::read_to_string(dir.join("blok.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let accounts = accounts(&config["connections"]["accounts"], &mut found);
    (found.into_iter().map(entry).collect(), accounts)
}

fn entry((name, c): (String, Declared)) -> Value {
    let mut out = json!({
        "name": name, "provider": c.provider, "optional": c.optional, "nodes": c.nodes,
    });
    if let Some(fields) = c.fields {
        out["fields"] = json!(fields);
    }
    out
}

fn node_connections(project: &crate::project::LoadedProject) -> ByName {
    let mut found = ByName::new();
    for (id, contract) in &project.contracts {
        for (name, needs) in &contract.connections {
            let c = found.entry(name.clone()).or_insert_with(|| Declared {
                provider: needs.provider.clone(),
                optional: true,
                nodes: BTreeSet::new(),
                fields: None,
            });
            c.optional &= needs.optional;
            c.nodes.insert(id.clone());
        }
    }
    found
}

/// The databases steps bind to the built-in SQL nodes, wherever a step may be (a branch, a
/// transaction, a loop). Optional: the panel gives an empty one the app's managed database.
fn sql_connections(value: &Value, found: &mut ByName) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| sql_connections(v, found)),
        Value::Object(step) => {
            let node = step.get("node").and_then(Value::as_str).unwrap_or_default();
            let name = value["connect"]["db"].as_str().unwrap_or_default();
            if SQL_NODES.contains(&node) && is_name(name, 64, "_.-") {
                let c = found.entry(name.to_owned()).or_insert_with(|| Declared {
                    provider: "sql".to_owned(),
                    optional: true,
                    nodes: BTreeSet::new(),
                    fields: None,
                });
                c.nodes.insert(node.to_owned());
            }
            step.values().for_each(|v| sql_connections(v, found));
        }
        _ => {}
    }
}

/// blok.json `connections.accounts`. Nobody types an account's values, a person connects it, so it
/// leaves `found`; the connection with its OAuth client, which no node declares, enters.
fn accounts(declared: &Value, found: &mut ByName) -> Value {
    let mut listed = Vec::new();
    let mut clients = Vec::new();
    for (name, account) in declared.as_object().into_iter().flatten() {
        let client = account["client"].as_str().unwrap_or_default();
        if !is_name(name, 63, "_-") || !is_name(client, 63, "_-") {
            continue;
        }
        let grant = account["grant"].as_str().unwrap_or("authorization_code");
        let person = grant == "authorization_code";
        listed.push(json!({ "name": name, "client": client, "person": person }));
        let nodes = found.remove(name).map(|c| c.nodes).unwrap_or_default();
        clients.push((client, grant, nodes));
    }
    for (client, grant, nodes) in clients {
        let c = found.entry(client.to_owned()).or_insert_with(|| Declared {
            provider: "oauth-client".to_owned(),
            optional: false,
            nodes: BTreeSet::new(),
            fields: Some(match grant {
                "jwt_bearer" => &["serviceAccount"],
                _ => &["clientId", "clientSecret"],
            }),
        });
        c.optional = false;
        c.nodes.extend(nodes);
    }
    Value::Array(listed)
}

/// A name the panel can keep a connection under: `max` characters, a letter or digit first.
fn is_name(name: &str, max: usize, marks: &str) -> bool {
    name.len() <= max
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || marks.contains(c))
}

#[cfg(test)]
#[path = "cloud_declared_tests.rs"]
mod tests;
