//! What Studio brings into the project where it is written (BLOK-446): a new node, one of the
//! catalog, a connector, a recipe, a block, or files a person wrote. Each is a plan first, which
//! says the files it would change; applied, it can be undone.

use std::collections::BTreeMap;

use async_trait::async_trait;
use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a plan does.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase", deny_unknown_fields)]
pub enum Ask {
    NewNode {
        node: String,
        runtime: String,
    },
    AddNode {
        node: String,
    },
    AddConnector {
        name: String,
    },
    /// An account of a connector in blok.json, for somebody to sign in to.
    AddAccount {
        name: String,
        connector: String,
        /// The connection with the OAuth client: `<provider>-app` unless said.
        #[serde(default)]
        client: Option<String>,
    },
    AddRecipe {
        name: String,
        /// The access rule its routes name, in a project that has rules (ADR 0060).
        #[serde(default)]
        access: Option<String>,
    },
    AddBlock {
        name: String,
        /// Where it keeps its data: `sql` unless said.
        #[serde(default)]
        adapter: Option<String>,
        /// Its optional parts.
        #[serde(default)]
        with: Vec<String>,
        #[serde(default)]
        access: Option<String>,
    },
    /// This project on the newest BLOK, as `blokctl upgrade` does, or on the release `to`.
    Upgrade {
        #[serde(default)]
        to: Option<String>,
    },
    /// Settings of blok.json by their `key` in `GET /settings`; `null` goes back to the default.
    Settings {
        set: BTreeMap<String, Value>,
    },
    /// Files of nodes, queries, templates and the like, by their path; `null` deletes one.
    Write {
        files: BTreeMap<String, Option<Text>>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub text: String,
    /// The `hash` of the file this was made from; `null`: the file is new.
    #[serde(default)]
    pub base: Option<String>,
}

/// Every answer is what the route sends.
#[async_trait]
pub trait ProjectPlans: Send + Sync {
    async fn make(&self, ask: Ask) -> Result<Value, BlokError>;
    /// The plans, the newest first, without their files.
    async fn list(&self) -> Result<Value, BlokError>;
    async fn read(&self, id: String) -> Result<Value, BlokError>;
    /// One file of a plan, before and after.
    async fn file(&self, id: String, file: String) -> Result<Value, BlokError>;
    /// Writes `text` in one of its files before it is applied, such as one with two versions.
    async fn edit(&self, id: String, file: String, text: String) -> Result<Value, BlokError>;
    /// Writes its files in the project, all or none.
    async fn apply(&self, id: String) -> Result<Value, BlokError>;
    async fn undo(&self, id: String) -> Result<Value, BlokError>;
    async fn discard(&self, id: String) -> Result<Value, BlokError>;
    /// The text and hash of a file of the project that holds no secret.
    async fn source(&self, file: String) -> Result<Value, BlokError>;
}
