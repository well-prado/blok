//! The Studio's Connections screen over the stores of a project: names, fields, versions, states
//! and who used what. No answer holds a field's value.

use std::collections::BTreeMap;

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_server::studio_api::v1::connections::{Connecting, ConnectionsPanel, NewValue, SignedIn};
use serde_json::{Map, Value, json};

use super::Connections;
use super::accounts::{Begun, Returned};
use super::db::{DbStore, bad, int, text};
use crate::project::ConnectionStoreKind;

/// How long the version before keeps being accepted after a change on the screen.
const GRACE_MS: i64 = 24 * 60 * 60 * 1_000;
/// A value shorter than this (`eu`, `true`) is no secret, and hiding it would spoil the text.
const SHORT: usize = 6;

impl Connections {
    /// The store with the read log and the audit, when the project keeps one.
    pub(crate) fn log(&self) -> Option<std::sync::Arc<DbStore>> {
        self.db.clone().or_else(|| {
            self.accounts
                .as_ref()
                .map(|accounts| std::sync::Arc::clone(accounts.db()))
        })
    }

    fn versioned(&self) -> Result<&DbStore, BlokError> {
        self.db.as_deref().ok_or_else(|| {
            bad(
                "not_versioned",
                "This app reads its connections from its environment. blok.json \"connections\": { \"store\": \"db\" } keeps them in its database, with versions.".to_owned(),
            )
        })
    }

    fn accounts(&self) -> Result<&super::accounts::Accounts, BlokError> {
        self.accounts.as_deref().ok_or_else(|| {
            bad(
                "not_found",
                "blok.json has no accounts (connections.accounts).".to_owned(),
            )
        })
    }

    /// The project's own file, when that is where its connections live and it is edited here.
    fn own_file(&self) -> Option<&super::env_file::EnvFile> {
        let own = self.kind == ConnectionStoreKind::Env;
        self.file.as_deref().filter(|_| own)
    }

    fn is_account(&self, name: &str) -> bool {
        self.accounts.as_ref().is_some_and(|a| a.has(name))
    }

    /// Every connection the app has, by name.
    pub(crate) async fn list(&self) -> Result<Vec<Value>, BlokError> {
        let mut found: BTreeMap<String, Value> = BTreeMap::new();
        let env = self.file.as_ref().map(|file| file.now().field_names());
        for (name, fields) in env.unwrap_or_else(|| self.env.field_names()) {
            let row = json!({
                "name": name, "kind": "fields", "source": "env", "state": "ok",
                "stateSinceAtMs": null, "version": null, "fields": fields,
            });
            found.insert(name, row);
        }
        if let Some(db) = &self.db {
            for name in db.names().await? {
                if let Some(row) = stored(db, &name).await? {
                    found.insert(name, row);
                }
            }
        }
        if let Some(accounts) = &self.accounts {
            for mut row in accounts.status().await? {
                row["source"] = json!("db");
                found.insert(row["name"].as_str().unwrap_or_default().to_owned(), row);
            }
        }
        Ok(found.into_values().collect())
    }
}

/// A connection of the `db` store; `None` when no version of it is left.
async fn stored(db: &DbStore, name: &str) -> Result<Option<Value>, BlokError> {
    let versions = db.versions(name).await?;
    let Some(newest) = versions.iter().find(|v| v.state == "active") else {
        return Ok(None);
    };
    let fields = db.current(name).await?.map(|current| {
        let names: Vec<String> = current.fields.into_keys().collect();
        (current.version, names)
    });
    let (version, names) = fields.clone().unwrap_or((newest.version, Vec::new()));
    let state = if fields.is_some() { "ok" } else { "unreadable" };
    let since = versions
        .iter()
        .find(|v| v.version == version)
        .map(|v| v.created_at_ms);
    Ok(Some(json!({
        "name": name, "kind": "fields", "source": "db", "state": state,
        "stateSinceAtMs": since, "version": version, "fields": names,
    })))
}

pub(super) fn read_row(row: &Map<String, Value>) -> Value {
    json!({
        "atMs": int(row, "at_ms"),
        "version": int(row, "version"),
        "runId": text(row, "run_id"),
        "step": text(row, "step"),
        "reader": text(row, "reader"),
        "replica": text(row, "replica"),
    })
}

#[async_trait]
impl ConnectionsPanel for Connections {
    fn can_write(&self) -> bool {
        self.db.is_some() || self.own_file().is_some()
    }

    fn can_connect(&self) -> bool {
        self.accounts.is_some()
    }

    fn store(&self) -> &'static str {
        match self.kind {
            ConnectionStoreKind::Env => "env",
            ConnectionStoreKind::Db => "db",
            ConnectionStoreKind::Cloud => "cloud",
        }
    }

    async fn list(&self) -> Result<Vec<Value>, BlokError> {
        Self::list(self).await
    }

    async fn versions(&self, name: &str) -> Result<Vec<Value>, BlokError> {
        let rows = self.versioned()?.versions(name).await?;
        if rows.is_empty() {
            return Err(bad(
                "not_found",
                format!("Connection \"{name}\" has no versions."),
            ));
        }
        Ok(rows
            .iter()
            .map(|row| {
                json!({
                    "version": row.version, "state": row.state, "served": row.served,
                    "createdBy": row.created_by, "createdAtMs": row.created_at_ms,
                    "retiresAtMs": row.retire_at_ms,
                })
            })
            .collect())
    }

    async fn reads(&self, name: &str, limit: u32) -> Result<Vec<Value>, BlokError> {
        let log = self.log().ok_or_else(|| {
            bad(
                "not_versioned",
                "This app keeps no record of who reads its connections; the db store does.".into(),
            )
        })?;
        let rows = log.reads_of(name, i64::from(limit)).await?;
        Ok(rows.iter().map(read_row).collect())
    }

    fn known(&self, provider: &str) -> Option<Value> {
        self.known.get(provider).cloned()
    }

    fn hide(&self, name: &str, text: &str) -> String {
        let held = self.store.resolve_connection(name).unwrap_or_default();
        // The longest first: one value may be the start of another.
        let mut values: Vec<String> = held.into_values().filter(|v| v.len() >= SHORT).collect();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let hidden = |text: String, value: &String| text.replace(value.as_str(), "[hidden]");
        values.iter().fold(text.to_owned(), hidden)
    }

    async fn write(
        &self,
        name: &str,
        value: NewValue,
        actor: &str,
    ) -> Result<Option<i64>, BlokError> {
        if self.is_account(name) {
            let why =
                format!("\"{name}\" is an account: connect it instead of writing its fields.");
            return Err(bad("conflict", why));
        }
        if let Some(file) = self.own_file() {
            return file.write(name, &value).map(|()| None);
        }
        let db = self.versioned()?;
        let held = if value.keep.is_empty() {
            BTreeMap::new()
        } else {
            let current = db.current(name).await?;
            current.map(|c| c.fields).unwrap_or_default()
        };
        let whole = value.over(&held)?.into_iter();
        let fields = whole.map(|(name, value)| (name, json!(value))).collect();
        db.rotate(name, &fields, actor, GRACE_MS).await.map(Some)
    }

    async fn remove(&self, name: &str, actor: &str) -> Result<(), BlokError> {
        if self.is_account(name) {
            let why = format!(
                "\"{name}\" is an account of blok.json: disconnect it, or take it out of the file."
            );
            return Err(bad("conflict", why));
        }
        match self.own_file() {
            Some(file) => file.remove(name),
            None => self.versioned()?.remove(name, actor).await,
        }
    }

    async fn connect(
        &self,
        name: &str,
        origin: &str,
        actor: &str,
        return_to: Option<&str>,
    ) -> Result<Connecting, BlokError> {
        let begun = self.accounts()?.begin(name, origin, actor, return_to);
        Ok(match begun.await? {
            Begun::Connected => Connecting::Done,
            Begun::Open { url, .. } => Connecting::Open(url),
        })
    }

    async fn disconnect(&self, name: &str, actor: &str) -> Result<(), BlokError> {
        self.accounts()?.disconnect(name, actor).await
    }

    async fn callback(&self, query: &BTreeMap<String, String>) -> Result<SignedIn, BlokError> {
        let Returned {
            name,
            result,
            return_to,
            choose,
        } = self.accounts()?.callback(query).await?;
        Ok(SignedIn {
            name,
            result,
            return_to,
            choose,
        })
    }
}
