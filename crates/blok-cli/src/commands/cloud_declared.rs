//! The connections and connected accounts an app declares, as `blokctl cloud deploy` tells the
//! panel (BLOK-471). The panel lists the same from a GitHub checkout, by the same rules
//! (blok-cloud `control-plane/lib/bindings.ts` and `detect.ts`): change both together.

use blok_domain::{ConnectionRequirement, NodeContract};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Data, not places where a node is named.
const DATA: [&str; 5] = ["inputs", "output", "body", "query", "result"];

/// One connection by name, from every node that uses it.
struct Declared {
    provider: Option<String>,
    /// True only while every use of it can do without.
    optional: bool,
    nodes: BTreeSet<String>,
    /// The fields to ask for, when the provider alone does not say.
    fields: Option<&'static [&'static str]>,
}

type ByName = BTreeMap<String, Declared>;

/// A node, its own name for a connection, and the app's name for it.
type Uses = BTreeSet<(String, String, String)>;

/// The `connections` and `accounts` of the deploy's detection: what the person must fill in the panel.
pub(super) fn declared(dir: &Path, project: &crate::project::LoadedProject) -> (Value, Value) {
    let config: Value = std::fs::read_to_string(dir.join("blok.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut uses = Uses::new();
    for (_, workflow) in &project.workflows {
        if let Ok(workflow) = serde_json::to_value(workflow) {
            collect(&workflow["trigger"], &mut uses);
            collect(&workflow["steps"], &mut uses);
        }
    }
    collect(&config["realtime"], &mut uses);
    let mut found = by_name(uses, &project.contracts, &config["providers"]);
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

/// The connections given to the nodes named in `value` (CLOUD-539), steps wherever they are, an
/// `auth.verify`, a stream's source, a room's guard: a node runs with a connection only when its
/// `connect` names one, so the app's names come from there.
fn collect(value: &Value, uses: &mut Uses) {
    let place = match value {
        Value::Array(items) => return items.iter().for_each(|v| collect(v, uses)),
        Value::Object(place) => place,
        _ => return,
    };
    let node = place.get("node").and_then(Value::as_str);
    if let Some(node) = node {
        for (handle, name) in value["connect"].as_object().into_iter().flatten() {
            add(uses, node, handle, name);
        }
        // A row holds the values; the app's connection is the key that opens them.
        for (_, sealed) in value["sealed"].as_object().into_iter().flatten() {
            add(uses, "crypto/decrypt@1", "key", &sealed["key"]);
        }
    }
    for (key, inner) in place {
        let read = node.is_some() && (key == "connect" || key == "sealed");
        if !read && !DATA.contains(&key.as_str()) {
            collect(inner, uses);
        }
    }
}

fn add(uses: &mut Uses, node: &str, handle: &str, name: &Value) {
    if let Some(name) = name.as_str().filter(|name| is_name(name, 64, "_.-")) {
        uses.insert((node.to_owned(), handle.to_owned(), name.to_owned()));
    }
}

/// `providers` is blok.json's: the node that stands for a family interface (`email/send@1`).
fn by_name(uses: Uses, own: &BTreeMap<String, NodeContract>, providers: &Value) -> ByName {
    let real = |node: String| {
        providers[&node]
            .as_str()
            .map_or(node.clone(), str::to_owned)
    };
    // The app's own nodes first: their provider says more than a built-in's "secret" or "http".
    let (mine, others): (Uses, Uses) = uses
        .into_iter()
        .map(|(node, handle, name)| (real(node), handle, name))
        .partition(|(node, _, _)| own.contains_key(node));
    let built_in = blok_engine::system_contracts();
    let mut found = ByName::new();
    for (node, handle, name) in mine.into_iter().chain(others) {
        let needs: Option<&ConnectionRequirement> = match own.get(&node) {
            Some(contract) => contract.connections.get(&handle),
            None => built_in
                .iter()
                .find(|c| c.id == node)
                .and_then(|c| c.connections.get(&handle)),
        };
        let provider = needs.map(|n| n.provider.clone());
        // A built-in node was given it on purpose; a database nobody fills gets the app's own.
        let optional = if own.contains_key(&node) {
            needs.is_some_and(|n| n.optional)
        } else {
            provider.as_deref() == Some("sql")
        };
        let c = found.entry(name).or_insert_with(|| Declared {
            provider: None,
            optional: true,
            nodes: BTreeSet::new(),
            fields: None,
        });
        c.provider = c.provider.take().or(provider);
        c.optional &= optional;
        c.nodes.insert(node);
    }
    found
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
            provider: Some("oauth-client".to_owned()),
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
