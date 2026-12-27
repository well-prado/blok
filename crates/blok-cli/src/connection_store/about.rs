//! What the catalog says of the connections of the connectors an app added, kept in `blok.lock`.

use std::collections::BTreeMap;
use std::path::Path;

use blok_registry::BlokLockfile;
use serde_json::{Value, json};

/// By provider: `{ connector, fields: { <name>: <about> }, test }`. A connector says more than one
/// of its nodes added alone, so it wins.
pub(super) fn known(project_dir: &Path) -> BTreeMap<String, Value> {
    let lock = BlokLockfile::load_or_default(&project_dir.join("blok.lock"));
    lock.map_or_else(|_| BTreeMap::new(), |lock| known_by(&lock))
}

/// What `lock` says.
pub(super) fn known_by(lock: &BlokLockfile) -> BTreeMap<String, Value> {
    let mut known = BTreeMap::new();
    for (name, locked) in lock.nodes.iter().chain(&lock.connectors) {
        let Some(about) = &locked.about else { continue };
        let handles = about.get("connections").and_then(Value::as_object);
        for connection in handles.into_iter().flat_map(serde_json::Map::values) {
            let Some(provider) = connection.get("provider").and_then(Value::as_str) else {
                continue;
            };
            let said = json!({
                "connector": name, "fields": connection.get("fields"), "test": about.get("test"),
            });
            known.insert(provider.to_owned(), said);
        }
    }
    known
}
