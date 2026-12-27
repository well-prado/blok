//! What Studio saved in the project's repository, on its way to the branch that is deployed
//! (BLOK-458). A server never changes what runs: the person's own deploy does, after the merge.

use async_trait::async_trait;
use blok_domain::BlokError;
use serde::Deserialize;
use serde_json::Value;

/// How the saved changes get to the branch that is deployed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// Asks for it, for somebody to look at it first.
    PullRequest,
    /// Joins them now.
    Merge,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    /// The `head` the person looked at: what others saved since is not published unseen.
    pub head: String,
    /// What the change does, in the person's words.
    #[serde(default)]
    pub message: Option<String>,
    /// The project's own way when absent.
    #[serde(default)]
    pub how: Option<How>,
    /// Join it with a failed test or a workflow that does not load.
    #[serde(default)]
    pub anyway: bool,
}

/// What waits to be published.
#[derive(Debug)]
pub struct Waiting {
    /// What the route answers.
    pub answer: Value,
    /// Each workflow's file it changes, with what it would hold, or nothing when it goes: to be
    /// checked.
    pub workflows: Vec<(String, Option<String>)>,
    /// The names of the queries it changes.
    pub queries: Vec<String>,
}

#[async_trait]
pub trait Publisher: Send + Sync {
    async fn waiting(&self) -> Result<Waiting, BlokError>;
    /// One file before and after, and what changed.
    async fn file(&self, file: &str) -> Result<Value, BlokError>;
    /// How it is published when nobody says.
    fn usual(&self) -> How;
    async fn publish(&self, who: &str, ask: &Publish) -> Result<Value, BlokError>;
    /// Goes back to what is deployed. `head` is what the person looked at.
    async fn discard(&self, who: &str, head: &str) -> Result<Value, BlokError>;
}
