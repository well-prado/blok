//! `POST /__blok/api/v1/connections/:name/test` (BLOK-447): proves a connection works with the call
//! its connector says is the cheapest read, on the app's own node. What it finds is kept as what a
//! step finds is.

use std::collections::BTreeMap;
use std::time::Instant;

use blok_domain::{BlokError, ErrorCategory, NodeContract};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::connection_state::rows;
use super::connections::ConnectionsPanel;
use crate::studio_api::StudioState;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(super) struct Ask {
    /// The inputs only the person knows: the ones the connector lists in `ask`, no other.
    inputs: Map<String, Value>,
    /// Yes to what `needs_confirmation` said the call costs.
    confirm: bool,
}

fn refuse(code: &str, category: ErrorCategory, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), "studio.connections", category)
}

fn no_test(why: impl Into<String>) -> BlokError {
    refuse("no_test", ErrorCategory::Conflict, why)
}

/// What the connector says of its test, and the node of this app it calls.
fn told<'a>(
    state: &'a StudioState,
    row: &Value,
    known: Option<&Value>,
) -> Result<(Value, &'a NodeContract), BlokError> {
    if row["state"] == "missing" {
        return Err(no_test("It has no value yet: write one, then test it."));
    }
    let test = known.map(|known| known["test"].clone()).unwrap_or_default();
    if let Some(why) = test["none"].as_str() {
        return Err(no_test(format!("No call can test it safely: {why}")));
    }
    let Some(node) = test["node"].as_str() else {
        let why = "Nobody says how to test it. A connector of the catalog does: `blokctl upgrade connector <name>` brings that of one added before beta.42.";
        return Err(no_test(why));
    };
    let contract = state.contracts.iter().find(|c| c.id == node);
    let contract = contract.ok_or_else(|| {
        no_test(format!(
            "Its test calls {node}, which this app does not have: `blokctl node add {node}`."
        ))
    })?;
    let acts = contract
        .effects
        .iter()
        .find(|e| e.split('.').next_back() != Some("read"));
    if let Some(effect) = acts
        && !test["why"].is_string()
    {
        let why = format!("{node} may change something ({effect}), and a test only reads.");
        return Err(no_test(why));
    }
    Ok((test, contract))
}

/// The inputs of the call, once the person gave what is asked of them.
fn inputs(test: &Value, ask: Ask) -> Result<Value, BlokError> {
    let mut inputs = test["inputs"].as_object().cloned().unwrap_or_default();
    let asked = test["ask"].as_array().into_iter().flatten();
    let asked: Vec<&str> = asked.filter_map(Value::as_str).collect();
    // Any other would make the call something else than the harmless read its connector chose.
    if let Some(name) = ask.inputs.keys().find(|n| !asked.contains(&n.as_str())) {
        let why = format!("The test does not ask for \"{name}\": its connector fixed the rest.");
        return Err(refuse("invalid_input", ErrorCategory::Validation, why));
    }
    inputs.extend(ask.inputs);
    let lacking: Vec<&str> = asked
        .into_iter()
        .filter(|name| !inputs.contains_key(*name))
        .collect();
    if !lacking.is_empty() {
        let why = format!(
            "Say {} in \"inputs\": only you know it.",
            lacking.join(", ")
        );
        let err = refuse("needs_inputs", ErrorCategory::Validation, why);
        return Err(err.with_details(json!({ "ask": lacking })));
    }
    if let Some(cost) = test["cost"].as_str().filter(|_| !ask.confirm) {
        let why = format!("The service charges for this call. {cost}");
        let err = refuse("needs_confirmation", ErrorCategory::Conflict, why);
        return Err(err.with_details(json!({ "cost": cost })));
    }
    Ok(Value::Object(inputs))
}

pub(super) async fn run(
    state: &StudioState,
    panel: &dyn ConnectionsPanel,
    name: &str,
    ask: Ask,
) -> Result<Value, BlokError> {
    let row = rows(state, panel).await?.into_iter();
    let row = row.into_iter().find(|row| row["name"] == *name);
    let row = row.ok_or_else(|| {
        let why = format!("The app has no connection \"{name}\".");
        refuse("not_found", ErrorCategory::NotFound, why)
    })?;
    let provider = row["provider"].as_str().unwrap_or_default().to_owned();
    let (test, contract) = told(state, &row, panel.known(&provider).as_ref())?;
    let node = contract.id.as_str();
    let inputs = inputs(&test, ask)?;
    let handle = contract
        .connections
        .iter()
        .find(|(_, c)| c.provider == provider);
    let connect: BTreeMap<String, String> = handle
        .map(|(handle, _)| (handle.clone(), name.to_owned()))
        .into_iter()
        .collect();
    let began = Instant::now();
    let answer = state.engine.call_guard_with(node, inputs, &connect).await;
    let took_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    // A code only a good key gets: there is nothing with that id, and the service said so.
    let passes = |err: &BlokError| {
        let codes = test["passes"].as_array().into_iter().flatten();
        codes.filter_map(Value::as_str).any(|code| code == err.code)
    };
    let failed = answer.err().filter(|err| !passes(err));
    if let Some(health) = state.engine.connection_health() {
        health.tested(name, node, failed.as_ref()).await?;
    }
    let error = match failed {
        None => Value::Null,
        // A service may quote the key it refused.
        Some(err) => json!({ "code": err.code, "message": panel.hide(name, &err.message) }),
    };
    Ok(
        json!({ "name": name, "ok": error.is_null(), "node": node, "tookMs": took_ms, "error": error }),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_call_that_costs_or_needs_something_asks_first() {
        let test = json!({ "node": "sheets/get-values@1", "inputs": { "range": "A1" }, "ask": ["id"], "cost": "One read." });
        let err = inputs(&test, Ask::default()).unwrap_err();
        assert_eq!(err.code, "needs_inputs");
        let given = json!({ "id": "s1" }).as_object().cloned().unwrap();
        let ask = |confirm| Ask {
            inputs: given.clone(),
            confirm,
        };
        assert_eq!(
            inputs(&test, ask(false)).unwrap_err().code,
            "needs_confirmation"
        );
        let sent = inputs(&test, ask(true)).unwrap();
        assert_eq!(sent, json!({ "range": "A1", "id": "s1" }));
    }
    #[test]
    fn the_inputs_a_connector_fixed_stay_as_they_are() {
        let test = json!({ "node": "turso/execute@1", "inputs": { "sql": "SELECT 1" }, "ask": ["id"], "why": "It only reads." });
        for given in [
            json!({ "id": "a", "sql": "DROP TABLE orders" }),
            json!({ "id": "a", "url": "https://example.test" }),
        ] {
            let ask = Ask {
                inputs: given.as_object().cloned().unwrap(),
                confirm: true,
            };
            assert_eq!(inputs(&test, ask).unwrap_err().code, "invalid_input");
        }
    }
}
