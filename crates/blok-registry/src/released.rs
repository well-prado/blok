//! The errors every node of an official block was released with (`blocks/released-errors.json`).

use std::collections::{BTreeMap, BTreeSet};

const RELEASED: &str = include_str!("../blocks/released-errors.json");

/// Error codes by node id. A block's contract is stable under its id (ADR 0044), so an app that
/// ejected it cannot rename them.
pub fn released_block_errors() -> BTreeMap<String, BTreeSet<String>> {
    serde_json::from_str(RELEASED).unwrap_or_default()
}
