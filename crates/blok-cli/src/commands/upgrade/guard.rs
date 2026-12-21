//! A block upgrade never silently breaks a workflow the app owns (ADR 0033 addendum, BLOK-208).
//!
//! A released node contract keeps its errors: a new one is a breaking change for every caller
//! the app wrote, which `blokctl upgrade` cannot edit. Before the blocks move, the upgrade notes
//! the errors of every block-owned contract and whether `blokctl check` passes; when the check
//! fails only after the upgrade, it names each contract whose errors grew and the app's own
//! workflows that call it, and exits non-zero.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use blok_registry::BlockInstallManifest;
use serde_json::Value;

/// The errors of each node contract an ejected block owns, by node id.
pub(super) type ContractErrors = BTreeMap<String, BTreeSet<String>>;

/// Every path an ejected block owns (`blocks/*.block.json` `files`).
fn block_owned(project_dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(project_dir.join("blocks")) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".block.json"))
        .filter_map(|p| BlockInstallManifest::load(&p).ok())
        .flat_map(|m| m.files.into_keys())
        .collect()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The errors of each block-owned contract as the project has it now.
pub(super) fn block_contract_errors(project_dir: &Path) -> ContractErrors {
    let mut out = ContractErrors::new();
    for rel in block_owned(project_dir) {
        if !rel.ends_with(".contract.json") {
            continue;
        }
        let Some(contract) = read_json(&project_dir.join(&rel)) else {
            continue;
        };
        let Some(id) = contract["id"].as_str() else {
            continue;
        };
        let errors = contract["errors"].as_array().into_iter().flatten();
        out.entry(id.to_owned())
            .or_default()
            .extend(errors.filter_map(Value::as_str).map(str::to_owned));
    }
    out
}

/// The node ids (same id, so the same version) that gained errors, with the new ones.
fn grown(before: &ContractErrors, after: &ContractErrors) -> Vec<(String, Vec<String>)> {
    after
        .iter()
        .filter_map(|(id, errors)| {
            let old = before.get(id)?;
            let added: Vec<String> = errors.difference(old).cloned().collect();
            (!added.is_empty()).then(|| (id.clone(), added))
        })
        .collect()
}

fn json_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
        if path.is_dir() {
            json_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "json")
            && !path.to_string_lossy().ends_with(".test.json")
        {
            out.push(path);
        }
    }
}

fn names_node(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.get("node").and_then(Value::as_str) == Some(id)
                || map.values().any(|v| names_node(v, id))
        }
        Value::Array(items) => items.iter().any(|v| names_node(v, id)),
        _ => false,
    }
}

/// The app's own workflow files (no block owns them) with a step that calls `id`.
fn app_callers(project_dir: &Path, owned: &BTreeSet<String>, id: &str) -> Vec<String> {
    let mut files = Vec::new();
    json_files(&project_dir.join("workflows"), &mut files);
    let mut callers: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(project_dir).ok()?.to_string_lossy();
            let rel = rel.replace('\\', "/");
            let doc = read_json(path)?;
            (!owned.contains(&rel) && names_node(&doc, id)).then_some(rel)
        })
        .collect();
    callers.sort();
    callers
}

/// Why `blokctl check` broke in this upgrade: each block contract whose errors grew and the
/// app's own workflows that call it.
pub(super) fn breaking_report(project_dir: &Path, before: &ContractErrors) -> String {
    let after = block_contract_errors(project_dir);
    let owned = block_owned(project_dir);
    let mut out = String::new();
    for (id, added) in grown(before, &after) {
        let _ = writeln!(
            out,
            "  BREAKING {id} can now fail with {}, an error its version did not have",
            added.join(", ")
        );
        for caller in app_callers(project_dir, &owned, &id) {
            let _ = writeln!(out, "    called by your {caller}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(pairs: &[(&str, &[&str])]) -> ContractErrors {
        pairs
            .iter()
            .map(|(id, e)| {
                let set = e.iter().map(|s| (*s).to_owned()).collect();
                ((*id).to_owned(), set)
            })
            .collect()
    }

    #[test]
    fn only_an_id_that_gains_errors_is_breaking() {
        let before = errors(&[("a/x@1", &["e1"]), ("a/y@1", &["e1", "e2"])]);
        let after = errors(&[
            ("a/x@1", &["e1", "e3"]),
            ("a/y@1", &["e1"]),
            ("a/x@2", &["e1", "e9"]),
        ]);
        assert_eq!(
            grown(&before, &after),
            vec![("a/x@1".to_owned(), vec!["e3".to_owned()])]
        );
    }

    #[test]
    fn a_step_anywhere_in_a_workflow_names_its_node() {
        let doc =
            serde_json::json!({ "steps": [{ "branch": { "steps": [{ "node": "a/x@1" }] } }] });
        assert!(names_node(&doc, "a/x@1"));
        assert!(!names_node(&doc, "a/x@2"));
    }
}
