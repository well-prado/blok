//! Boundary-only Blok 2.x -> Blok 3 canonical IR migrator (`blokctl migrate v2`).
//!
//! Keeps `blok-domain` 100% pure of legacy `js/` expression strings, `set_var`, and `steps[].use`.

use std::collections::BTreeMap;

use blok_domain::{BlokError, Entry, OrderedInputs, Step, Workflow};
use serde_json::{Map, Value};

/// Migrates a legacy Blok 2.x JSON workflow into clean Blok 3 IR plus human-readable migration notes.
pub fn migrate_v2_workflow_json(raw: &str) -> Result<(Workflow, Vec<String>), BlokError> {
    let val: Value = serde_json::from_str(raw).map_err(|e| {
        BlokError::invalid_input(format!("Invalid legacy JSON: {e}"), "cli.migrate")
    })?;
    let obj = val.as_object().ok_or_else(|| {
        BlokError::invalid_input("Legacy workflow root must be a JSON object.", "cli.migrate")
    })?;

    let mut notes = Vec::new();
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("MigratedWorkflow")
        .to_owned();
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| Some("1.0.0".to_owned()));
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let legacy_steps = obj
        .get("steps")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut steps = Vec::with_capacity(legacy_steps.len());
    for (idx, item) in legacy_steps.iter().enumerate() {
        if let Some(step_obj) = item.as_object() {
            steps.push(Entry::Step(migrate_v2_step(idx, step_obj, &mut notes)?));
        }
    }

    let workflow = Workflow {
        schema: Some("../.blok/project-workflow.schema.json".to_owned()),
        name,
        description,
        version,
        trigger: None,
        steps,
        result: obj
            .get("result")
            .map(|r| rewrite_legacy_expr(r, &mut notes)),
    };
    Ok((workflow, notes))
}

fn migrate_v2_step(
    idx: usize,
    step_obj: &Map<String, Value>,
    notes: &mut Vec<String>,
) -> Result<Step, BlokError> {
    let step_name = step_obj
        .get("name")
        .or_else(|| step_obj.get("id"))
        .and_then(Value::as_str)
        .map_or_else(|| format!("step_{idx}"), ToOwned::to_owned);
    let node = step_obj
        .get("node")
        .or_else(|| step_obj.get("use"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BlokError::invalid_input(
                format!("Legacy step \"{step_name}\" is missing `node` / `use`."),
                "cli.migrate",
            )
        })?
        .to_owned();
    if step_obj.contains_key("set_var") {
        notes.push(format!(
            "Removed deprecated `set_var` from step \"{step_name}\"."
        ));
    }
    let mut inputs = OrderedInputs::new();
    if let Some(in_obj) = step_obj.get("inputs").and_then(Value::as_object) {
        for (k, v) in in_obj {
            inputs.insert(k.clone(), rewrite_legacy_expr(v, notes));
        }
    }
    Ok(Step {
        name: step_name,
        node,
        inputs,
        connect: BTreeMap::new(),
        condition: None,
        each: None,
        concurrency: None,
        on_error: None,
        undo: None,
    })
}

fn rewrite_legacy_expr(val: &Value, notes: &mut Vec<String>) -> Value {
    match val {
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix("js/ctx.request.") {
                let converted = format!("${{request.{rest}}}");
                notes.push(format!("Converted \"{s}\" -> \"{converted}\"."));
                Value::String(converted)
            } else if let Some(rest) = s.strip_prefix("js/ctx.state.") {
                let converted = format!("${{{rest}}}");
                notes.push(format!("Converted \"{s}\" -> \"{converted}\"."));
                Value::String(converted)
            } else {
                Value::String(s.clone())
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|i| rewrite_legacy_expr(i, notes))
                .collect(),
        ),
        Value::Object(map) => {
            let rewritten: Map<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), rewrite_legacy_expr(v, notes)))
                .collect();
            Value::Object(rewritten)
        }
        other => other.clone(),
    }
}
