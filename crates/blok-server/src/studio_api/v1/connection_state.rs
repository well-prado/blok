//! What the Connections screen says of each connection beyond its store (BLOK-447): what the nodes
//! that take it ask for, who uses it, what is left of its budget, and the steps a service refused
//! it in. The last two come from the engine's own calls, never from a guess.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::{BlokError, NodeContract};
use blok_engine::{Refusal, Spent, connection_key};
use serde_json::{Value, json};

use super::connections::ConnectionsPanel;
use crate::studio_api::StudioState;

/// How the app's workflows use one connection.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Use {
    pub(super) workflows: BTreeSet<String>,
    /// What the nodes that take it call its service.
    pub(super) providers: BTreeSet<String>,
    /// Whether some node that takes it does not run without it.
    pub(super) needed: bool,
}

/// Who uses each connection, by the name the workflows give it.
pub(super) fn uses(state: &StudioState) -> BTreeMap<String, Use> {
    let contracts: BTreeMap<&str, &NodeContract> =
        state.contracts.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut uses: BTreeMap<String, Use> = BTreeMap::new();
    for (id, workflow) in state.workflows.iter() {
        let Ok(doc) = serde_json::to_value(workflow) else {
            continue;
        };
        bound(&doc, &mut |name, node, handle| {
            let of_it = uses.entry(name.to_owned()).or_default();
            of_it.workflows.insert(id.clone());
            let needs = node.and_then(|node| contracts.get(node)?.connections.get(handle));
            of_it
                .providers
                .extend(needs.map(|needs| needs.provider.clone()));
            of_it.needed |= needs.is_none_or(|needs| !needs.optional);
        });
    }
    uses
}

/// Calls `see` with each connection a workflow binds: its name, and the node and handle it goes to.
fn bound(doc: &Value, see: &mut impl FnMut(&str, Option<&str>, &str)) {
    match doc {
        Value::Object(map) => {
            let node = map.get("node").and_then(Value::as_str);
            let connect = map.get("connect").and_then(Value::as_object);
            for (handle, name) in connect.into_iter().flatten() {
                if let Some(name) = name.as_str() {
                    see(name, node, handle);
                }
            }
            let sealed = map.get("sealed").and_then(Value::as_object);
            for (handle, sealed) in sealed.into_iter().flatten() {
                if let Some(key) = sealed["key"].as_str() {
                    // The key opens the field; it is not what the node gets.
                    see(key, None, handle);
                }
            }
            map.values().for_each(|value| bound(value, see));
        }
        Value::Array(items) => items.iter().for_each(|value| bound(value, see)),
        _ => {}
    }
}

/// The app's connections, with the ones its workflows need and nobody gave. One that every node
/// that takes it can go without is not missing (BLOK-704).
pub(super) async fn rows(
    state: &StudioState,
    panel: &dyn ConnectionsPanel,
) -> Result<Vec<Value>, BlokError> {
    let mut rows = panel.list().await?;
    let bound = uses(state);
    let given: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| Some(connection_key(row["name"].as_str()?)))
        .collect();
    let needed = bound.iter().filter(|(_, of)| of.needed).map(|(n, _)| n);
    for name in needed.filter(|n| !given.contains(&connection_key(n))) {
        rows.push(json!({
            "name": name, "kind": "fields", "source": null, "state": "missing",
            "stateSinceAtMs": null, "version": null, "fields": [],
        }));
    }
    let (refusals, spent) = match state.engine.connection_health() {
        Some(health) => (health.refusals().await?, health.spent().await?),
        None => Default::default(),
    };
    for row in &mut rows {
        let key = connection_key(row["name"].as_str().unwrap_or_default());
        let mut used = Use::default();
        for (_, of) in bound.iter().filter(|(name, _)| connection_key(name) == key) {
            used.workflows.extend(of.workflows.iter().cloned());
            used.providers.extend(of.providers.iter().cloned());
        }
        asked(row, &used, panel);
        row["usedBy"] = json!(used.workflows);
        row["budget"] = spent.get(&key).map_or(Value::Null, budget);
        refused(row, refusals.get(&key).map_or(&[], Vec::as_slice));
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(rows)
}

/// `provider` and `asks`: the fields its nodes read, and whether each is there. Without a word of
/// the catalog, the fields it holds are all there is to say.
/// `given` is null for every field of a connection whose fields nobody here can name.
fn asked(row: &mut Value, used: &Use, panel: &dyn ConnectionsPanel) {
    let provider = used.providers.first().cloned();
    let provider = provider.or_else(|| row["provider"].as_str().map(str::to_owned));
    let known = provider.as_deref().and_then(|p| panel.known(p));
    let unknown = row["fields"].is_null();
    let holds: BTreeSet<&str> = row["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let said = known.as_ref().and_then(|known| known["fields"].as_object());
    let mut asks: Vec<Value> = said
        .into_iter()
        .flatten()
        .map(|(name, about)| {
            let about = about.as_str().unwrap_or_default();
            let given = (!unknown).then(|| holds.contains(name.as_str()));
            json!({
                "name": name, "about": about, "optional": about.starts_with("Optional"),
                "secret": about.contains("(secret)"), "given": given,
            })
        })
        .collect();
    let extra = holds
        .iter()
        .filter(|name| said.is_none_or(|said| !said.contains_key(**name)));
    // Nobody said whether it is a secret, so a form hides what is typed.
    asks.extend(extra.map(|name| {
        json!({ "name": name, "about": null, "optional": true, "secret": true, "given": true })
    }));
    let connector = known.as_ref().map(|known| known["connector"].clone());
    let tests = known
        .as_ref()
        .is_some_and(|known| known["test"]["node"].is_string());
    row["provider"] = json!(provider);
    row["connector"] = json!(connector);
    row["asks"] = json!(asks);
    row["canTest"] = json!(tests && row["state"] != "missing");
}

fn budget(spent: &Spent) -> Value {
    json!({
        "limit": spent.limit, "perMs": spent.per_ms, "used": spent.used,
        "resetAtMs": spent.reset_at_ms,
    })
}

/// `refused`: since when, and the workflows that stopped with it. What was refused before the value
/// it holds now says nothing of that one.
fn refused(row: &mut Value, refusals: &[Refusal]) {
    let since = row["stateSinceAtMs"].as_i64().unwrap_or(i64::MIN);
    let of_this = refusals.iter().filter(|r| r.last_ms >= since);
    let stopped: Vec<&Refusal> = of_this.collect();
    let Some(first) = stopped.iter().map(|r| r.since_ms).min() else {
        row["refused"] = Value::Null;
        return;
    };
    let first = first.max(since);
    let last = stopped.iter().max_by_key(|r| r.last_ms);
    row["refused"] = json!({
        "sinceAtMs": first,
        "lastAtMs": last.map(|r| r.last_ms),
        "code": last.map(|r| &r.code),
        "node": last.map(|r| &r.node),
        "stopped": stopped.iter().filter(|r| r.workflow.is_some()).map(|r| json!({
            "workflow": r.workflow, "step": r.step, "runId": r.run_id,
            "sinceAtMs": r.since_ms.max(since), "lastAtMs": r.last_ms,
        })).collect::<Vec<_>>(),
    });
    // An account's own state says more: whether it takes a person to connect it again.
    if row["state"] == "ok" {
        row["state"] = json!("refused");
        row["stateSinceAtMs"] = json!(first);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn refusal(since_ms: i64, last_ms: i64) -> Refusal {
        Refusal {
            workflow: Some("workflows/pay@1".to_owned()),
            step: Some("charge".to_owned()),
            node: "psp/charge@1".to_owned(),
            code: "unauthorized".to_owned(),
            run_id: Some("run_1".to_owned()),
            since_ms,
            last_ms,
        }
    }

    #[test]
    fn a_refusal_of_the_value_before_is_not_of_this_one() {
        let mut row = json!({ "state": "ok", "stateSinceAtMs": 50 });
        refused(&mut row, &[refusal(10, 40)]);
        assert_eq!(row["state"], "ok");
        assert_eq!(row["refused"], Value::Null);
        refused(&mut row, &[refusal(10, 60)]);
        assert_eq!(row["state"], "refused");
        assert_eq!(row["refused"]["sinceAtMs"], 50);
        assert_eq!(row["refused"]["stopped"][0]["workflow"], "workflows/pay@1");

        let mut account = json!({ "state": "reconnect", "stateSinceAtMs": null });
        refused(&mut account, &[refusal(10, 60)]);
        assert_eq!(account["state"], "reconnect");
    }
}
