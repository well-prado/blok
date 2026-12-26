//! Where each entry of a workflow is written, kept beside the graph and never in it: the graph is
//! hashed, and moving a step down a line is no new workflow.
use std::collections::BTreeMap;

use serde_json::{Value, json};

/// The first and last line (from 1) of each entry, by its JSON pointer in the workflow:
/// `/steps/2/conditions/0/steps/1`.
pub type Lines = BTreeMap<String, (u32, u32)>;

/// The key an entry carries its place under until [`take`] moves it out.
const KEY: &str = "@lines";

/// Notes where `entry` is written, unless something closer to it already did.
pub(crate) fn note(entry: &mut Value, first: u32, last: u32) {
    if let Value::Object(map) = entry {
        map.entry(KEY).or_insert_with(|| json!([first, last]));
    }
}

/// Moves the places out of a workflow's `steps`.
pub(crate) fn take(steps: &mut [Value]) -> Lines {
    let mut lines = Lines::new();
    for (index, step) in steps.iter_mut().enumerate() {
        walk(step, &format!("/steps/{index}"), &mut lines);
    }
    lines
}

fn walk(value: &mut Value, at: &str, lines: &mut Lines) {
    match value {
        Value::Object(map) => {
            if let Some(place) = map.remove(KEY)
                && let Ok(place) = serde_json::from_value(place)
            {
                lines.insert(at.to_owned(), place);
            }
            // Inputs are data: nothing in them is an entry.
            for (key, inner) in map.iter_mut().filter(|(key, _)| *key != "inputs") {
                walk(inner, &format!("{at}/{key}"), lines);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter_mut().enumerate() {
                walk(inner, &format!("{at}/{index}"), lines);
            }
        }
        _ => {}
    }
}
