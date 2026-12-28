//! Asking for a workflow in words (BLOK-451): the person's own AI model turns them into a draft,
//! made of nodes that exist and checked like any other. Nothing here writes the project: the
//! answer goes to the page, where the person takes it or not.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;

/// What the person wants of a workflow.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    /// Where the workflow is, or will be: `workflows/v1/orders/create/create.json`.
    pub file: String,
    /// What the file would hold now.
    pub text: String,
    pub words: String,
}

/// The account of the person's AI model.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    /// `anthropic`, or `openai` for whoever speaks its Chat Completions.
    pub provider: String,
    /// Left out, the one kept stays, while the provider and the address do too.
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Another address of the same API.
    #[serde(default)]
    pub api_base: Option<String>,
}

/// Its key is never shown.
impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("provider", &self.provider)
            .field("has_key", &self.api_key.is_some())
            .field("model", &self.model)
            .field("api_base", &self.api_base)
            .finish()
    }
}

/// A workflow the project has, as a step that calls it sees it.
#[derive(Debug, Clone)]
pub struct Callable {
    pub id: String,
    pub description: Option<String>,
    pub input: Option<Value>,
}

/// What `POST /check` answers for a text of the asked file; `None` when it stopped halfway.
pub type Check = Arc<dyn Fn(String) -> BoxFuture<'static, Option<Value>> + Send + Sync>;

/// Who asks, and what their browser keeps of their account.
#[derive(Clone, Default)]
pub struct Person {
    /// Nobody signs in to `blokctl dev`: whoever has its key is the person at this computer.
    pub id: Option<String>,
    /// What [`Browser::Keep`] gave it.
    pub kept: Option<String>,
}

/// Without what the browser keeps, sealed as it is.
impl std::fmt::Debug for Person {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown = f.debug_struct("Person");
        shown.field("id", &self.id).finish_non_exhaustive()
    }
}

/// What the browser of a person is to do with what it keeps.
#[derive(Clone, PartialEq, Eq)]
pub enum Browser {
    /// Nothing: the account is not in the browser.
    Same,
    Keep {
        sealed: String,
        seconds: u64,
    },
    Forget,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Same => "Same",
            Self::Keep { .. } => "Keep",
            Self::Forget => "Forget",
        })
    }
}

/// What the app knows and the model may be told: names and contracts, never a run or a value.
#[derive(Clone)]
pub struct Known {
    pub nodes: Arc<Vec<NodeContract>>,
    pub workflows: Vec<Callable>,
    pub connections: Vec<String>,
    pub check: Check,
}

impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Known")
            .field("nodes", &self.nodes.len())
            .field("workflows", &self.workflows.len())
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

/// Every answer is what the route sends.
#[async_trait]
pub trait Assistant: Send + Sync {
    /// The account of `person`, without its key; `"set": false` when there is none to ask with.
    fn account(&self, person: &Person) -> Value;
    fn keep(&self, person: &Person, account: &Account) -> Result<(Value, Browser), BlokError>;
    fn forget(&self) -> Result<(Value, Browser), BlokError>;
    /// The workflow the words ask for. Dropping the future stops the model.
    async fn write(&self, person: Person, ask: Ask, known: Known) -> Result<Value, BlokError>;
}
