//! A block node's contract never gains an error under the same id (BLOK-208, ADR 0044).
//!
//! The app's own workflows call block nodes, and `blokctl upgrade` never edits them: a new error
//! on `auth/verify-credentials@1` made every app's signup route fail `blokctl check`. Each block
//! node's errors are recorded in `blocks/released-errors.json`; a contract may drop one, never
//! add one. A node that must fail in a new way ships as `@N+1` (its own folder `nodes/vN+1/`)
//! next to the old one, and the block's workflows move to it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use blok_registry::{block_features, builtin_block_catalog, with_features};
use serde_json::Value;

const RELEASED: &str = include_str!("../blocks/released-errors.json");

/// Every node contract every adapter of every block ejects, with all its features on.
fn contract_errors() -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for block in builtin_block_catalog() {
        for adapter in &block.supported_adapters {
            let features: Vec<String> = block_features(&block.slug)
                .iter()
                .filter(|f| adapter != "memory" && f.name != "tenants")
                .map(|f| f.name.to_owned())
                .collect();
            let selected = with_features(&block, adapter, &features).unwrap();
            for file in selected.files_for(adapter) {
                if !file.relative_path.ends_with(".contract.json") {
                    continue;
                }
                let contract: Value = serde_json::from_str(&file.content)
                    .unwrap_or_else(|e| panic!("{}: {e}", file.relative_path));
                let errors = contract["errors"].as_array().cloned().unwrap_or_default();
                out.entry(contract["id"].as_str().unwrap().to_owned())
                    .or_default()
                    .extend(errors.iter().map(|e| e.as_str().unwrap().to_owned()));
            }
        }
    }
    out
}

#[test]
fn no_block_node_gains_an_error_under_its_id() {
    let released: BTreeMap<String, BTreeSet<String>> = serde_json::from_str(RELEASED).unwrap();
    let mut problems = Vec::new();
    for (id, errors) in contract_errors() {
        let Some(known) = released.get(&id) else {
            problems.push(format!(
                "{id} is new: add \"{id}\": {} to blocks/released-errors.json",
                serde_json::to_string(&errors).unwrap_or_default()
            ));
            continue;
        };
        let added: Vec<&String> = errors.difference(known).collect();
        if !added.is_empty() {
            problems.push(format!(
                "{id} gained {added:?}: every app workflow that calls it breaks on upgrade; \
                 ship the new behaviour as the next version of the node instead"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
