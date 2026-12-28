//! The project's workflow files as Studio edits them (BLOK-442). `blokctl dev` has them; an app
//! that runs what was deployed does not, since an edit gets there through Git.

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A workflow file somebody writes, or its draft.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Written {
    /// The whole file, as JSON.
    pub text: String,
    /// The `hash` of the file this was made from; `null`: the file is new.
    #[serde(default)]
    pub base: Option<String>,
    /// The `hash` of the draft this takes the place of; `null`: there was none.
    #[serde(default)]
    pub draft: Option<String>,
    /// Keep `text` to the byte. Otherwise only what it says differently is changed in the file.
    #[serde(default)]
    pub exact: bool,
    /// The queries written with it, by name: `orders/one` for `queries/orders/one.sql`.
    #[serde(default)]
    pub queries: BTreeMap<String, QueryText>,
}

/// What the file of a query becomes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryText {
    pub text: String,
    /// The `hash` of the file this was made from; `null`: the query is new.
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// A workflow, or a folder of them, to `to`; whoever calls it calls it there.
    Move,
    /// A workflow as the draft of a new one at `to`.
    Copy,
    Delete,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Change {
    pub action: Action,
    /// From the project's folder: `workflows/v1/orders/create/create.json`, or a folder.
    pub file: String,
    #[serde(default)]
    pub to: Option<String>,
    /// Only say what would change.
    #[serde(default)]
    pub dry_run: bool,
    /// Delete it even when others call it.
    #[serde(default)]
    pub force: bool,
}

/// An edit `blokctl dev` could not take: what was served before it still is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotReloaded {
    /// The file at fault, from the project's folder, when the error tells which.
    pub file: Option<String>,
    pub line: Option<u32>,
    pub message: String,
    pub at_ms: u64,
}

/// Every answer is what the route sends, except where it says otherwise.
pub trait ProjectFiles: Send + Sync {
    /// The same files, changed in the name of `who`. `None` where nobody is told apart.
    fn acting(&self, who: &str) -> Option<Arc<dyn ProjectFiles>> {
        let _ = who;
        None
    }
    /// Whether what is written stays on this computer, where a draft may also run. Otherwise it
    /// goes to a repository others read (BLOK-458), and nothing of it runs here.
    fn stays_here(&self) -> bool {
        true
    }
    /// The queries as they are where a save goes, each with the `base` to save it over, when that
    /// is not the folder the app runs from. Not what a route sends.
    fn queries(&self) -> Result<Option<BTreeMap<String, QueryText>>, BlokError> {
        Ok(None)
    }
    /// `blok.json` as it is where a save goes, in the same case. Not what a route sends.
    fn settings(&self) -> Result<Option<QueryText>, BlokError> {
        Ok(None)
    }
    /// Whether `key` is the one made when this process started.
    fn allows(&self, key: &str) -> bool;
    /// Names this process to who knows its key, without telling the key.
    fn instance(&self) -> String;
    /// A word that opens Studio with the key, once and for a minute: a command that opens a browser
    /// shows its arguments to every user of the machine.
    fn ticket(&self) -> Result<String, BlokError>;
    /// The key, for a ticket nobody used yet.
    fn redeem(&self, ticket: &str) -> Option<String>;
    /// The edits that did not reload, until they do. Not what a route sends.
    fn not_reloaded(&self) -> Vec<NotReloaded> {
        Vec::new()
    }
    /// Why the pages' own dev server does not run, when the project has pages. Not what a route
    /// sends.
    fn client_off(&self) -> Option<String> {
        None
    }
    /// The file's text and hash, and its draft.
    fn open(&self, file: &str) -> Result<Value, BlokError>;
    fn save(&self, file: &str, written: &Written) -> Result<Value, BlokError>;
    /// The request of the case `name` in the test file beside the workflow `file`, as written.
    fn case(&self, file: &str, name: &str) -> Result<Value, BlokError>;
    /// Adds a case to that test file, which it makes when there is none.
    fn add_case(&self, file: &str, case: &Value) -> Result<Value, BlokError>;
    fn drafts(&self) -> Result<Vec<Value>, BlokError>;
    fn keep_draft(&self, file: &str, written: &Written) -> Result<Value, BlokError>;
    /// Drops the draft whose hash is `draft`.
    fn drop_draft(&self, file: &str, draft: &str) -> Result<Value, BlokError>;
    fn change(&self, change: &Change) -> Result<Value, BlokError>;
    /// Where the workflow's blocks are on the canvas: `null` when nobody moved one.
    fn layout(&self, file: &str) -> Result<Value, BlokError>;
    fn set_layout(&self, file: &str, layout: &Value) -> Result<Value, BlokError>;
}
