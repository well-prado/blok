//! `db/touch@1`: `db/write@1` for a write that may be lost or repeated without harm: a sweep that
//! runs every second, a `last_used_at`. Its effect is `db.touch`, so the run stays without a
//! journal, and the caller answers for the SQL being safe to run twice or not at all.

use std::sync::Arc;

use blok_domain::{DB_TOUCH, NodeContract};

use super::SystemDeps;
use super::write::{contract as write_contract, node};
use crate::ports::NodeHandler;

pub const ID: &str = "db/touch@1";

/// As `db/write@1`: input `{query, params?, expect?}`; output `{rows, rowsAffected}`.
pub fn contract() -> NodeContract {
    let mut contract = write_contract();
    ID.clone_into(&mut contract.id);
    contract.effects = vec![DB_TOUCH.to_owned()];
    contract
}

/// Registered when the engine lends the project database or reaches others.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    node(contract(), deps)
}
