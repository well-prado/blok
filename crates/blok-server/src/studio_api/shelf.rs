//! What Studio's catalog of blocks shows beside the nodes the app has loaded (BLOK-438): where each
//! is written and what checked it, which connections are set, and the nodes the project could add.
//! `blokctl` knows these from the project's folder; an app without it answers with less.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract, Workflow};
use serde::Serialize;
use serde_json::Value;

use crate::studio_api::WorkflowSource;

/// Read at each request, so a test run or a connection added a moment ago shows.
pub trait Shelf: Send + Sync {
    /// The names and providers of the connections that are set, never a value of theirs; `None`
    /// where only the app knows.
    fn connected(&self) -> Option<BTreeSet<String>>;

    /// The nodes the project could add.
    fn offers(&self) -> Offers;

    /// What is known of a node the app has.
    fn facts(&self, id: &str) -> Facts;

    /// The blocks, connectors and recipes there are, and which the project has.
    fn packs(&self) -> Value {
        Value::Null
    }

    /// Every table the project's migrations make, and the block whose migration it is.
    fn tables_made(&self) -> BTreeMap<String, Option<String>> {
        BTreeMap::new()
    }

    /// The SQL of a named query (`queries/<name>.sql`).
    fn query(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }

    /// The names of the queries there are.
    fn queries(&self) -> Vec<String> {
        Vec::new()
    }

    /// The code of the handlers of these nodes, by node: of those the project has.
    fn code_of(&self, nodes: &BTreeSet<&str>) -> BTreeMap<String, String> {
        let _ = nodes;
        BTreeMap::new()
    }

    /// A BLOK release newer than this one, where the project can be upgraded; `None` too while
    /// nobody knows.
    fn newer_blok(&self) -> Option<String> {
        None
    }

    /// The workflow `text` would be as the project's `file`, which is not written. `nodes` are the
    /// ids a Rust or TypeScript workflow may name.
    fn draft(&self, file: &str, text: &str, nodes: &[String]) -> Result<Draft, BlokError>;
}

/// A workflow somebody is writing.
#[derive(Debug, Clone)]
pub struct Draft {
    pub id: String,
    pub workflow: Workflow,
    pub source: WorkflowSource,
    /// The verifier's rules this workflow accepts (blok.json `verifyAllow`); `None`: it is off.
    pub accepts: Option<Vec<String>>,
    /// Its findings stop the check (blok.json `"verify": "strict"`).
    pub strict: bool,
}

/// What a list draws of a workflow the project could add, as `GET /workflows` says it of its own.
#[must_use]
pub fn drawn(id: &str, workflow: &Workflow) -> Value {
    Value::Object(crate::studio_api::v1::graph::drawn(id, workflow))
}

/// Where a node comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// `project`, `builtin`, `block` or `catalog`.
    pub kind: &'static str,
    /// The block (`@blok/auth`) or the connector (`slack`) it is part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// A node the project does not have and could add.
#[derive(Debug, Clone)]
pub struct Offer {
    pub contract: NodeContract,
    pub source: Source,
    /// The command that adds it.
    pub add: String,
    /// What it is filed under in the catalog: `payments`, `messaging`.
    pub category: Option<String>,
    /// Its icon when the contract names none.
    pub icon: Option<String>,
    pub keywords: Vec<String>,
    /// What each connection holds, by handle: field to what it is.
    pub fields: Value,
}

#[derive(Debug, Clone, Default)]
pub struct Offers {
    pub nodes: Arc<Vec<Offer>>,
    pub catalog: CatalogState,
}

/// How the BLOK catalog stands: it is fetched the first time somebody asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CatalogState {
    Ready,
    /// Asked for; the same request answers with it in a moment.
    Loading,
    Unreachable,
    /// Nodes are added where the project is written, not here.
    #[default]
    Off,
}

/// What the project's folder says of one of its nodes.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Facts {
    /// The file of its contract, from the project's folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Its handler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
    /// The block, connector or catalog node it was added from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Source>,
    /// `None`: it has no test.
    pub tests: Option<Tests>,
    /// The proof's receipt; `None` when it was never proved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proved: Option<Checked>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tests {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The name of each case.
    pub cases: Vec<String>,
    /// The last `blokctl test` here; `None` when it never ran.
    pub last: Option<Checked>,
}

/// A check that ran, and whether the node is still as it was then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    pub ok: bool,
    /// The files changed since, so it says nothing of the node as it is.
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    /// The names of what failed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}
