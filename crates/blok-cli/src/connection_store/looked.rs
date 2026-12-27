//! The Connections screen of a Studio that is not the app's (`studio serve --tickets`, BLOK-558):
//! which connections there are, how they are and who read them, from what the panel named and what
//! the app's database says in clear. It has no key, opens no value and changes nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::SqlGateway;
use blok_registry::BlokLockfile;
use blok_server::studio_api::v1::connections::{Connecting, ConnectionsPanel, NewValue, SignedIn};
use serde_json::{Map, Value, json};

use super::accounts::{self, AccountConfig};
use super::db::{bad, int, query, text};
use super::panel::read_row;
use crate::project::{ConnectionStoreKind, ProjectConnectionsConfig};

/// What a project's connections are, seen from outside the app.
pub(crate) struct LookedAt {
    /// The ones the app gets in its environment, by name, with the names of their fields.
    given: BTreeMap<String, Vec<String>>,
    store: ConnectionStoreKind,
    accounts: BTreeMap<String, AccountConfig>,
    known: BTreeMap<String, Value>,
    sql: Arc<dyn SqlGateway>,
}

impl LookedAt {
    pub(crate) fn new(
        config: ProjectConnectionsConfig,
        given: BTreeMap<String, Vec<String>>,
        lock: &BlokLockfile,
        sql: Arc<dyn SqlGateway>,
    ) -> Self {
        let mut known = super::about::known_by(lock);
        for said in known.values_mut() {
            // A test calls the service with the value, and only the app has it.
            said["test"] = Value::Null;
        }
        Self {
            given,
            store: config.store.unwrap_or(ConnectionStoreKind::Env),
            accounts: config.accounts,
            known,
            sql,
        }
    }

    /// The connections of the `db` store, each at its newest active version.
    async fn stored(&self) -> Result<Vec<Value>, BlokError> {
        if self.store != ConnectionStoreKind::Db {
            return Ok(Vec::new());
        }
        let sql = "SELECT v.name, v.version, v.created_at_ms FROM blok_secret_versions v
             JOIN (SELECT name, MAX(version) AS version FROM blok_secret_versions
                   WHERE state = 'active' GROUP BY name) n
               ON n.name = v.name AND n.version = v.version
             ORDER BY v.name";
        let rows = query(&self.sql, sql, vec![]).await?;
        let stored = rows.iter().map(|row| {
            json!({
                "name": text(row, "name"), "kind": "fields", "source": "db", "state": "ok",
                "stateSinceAtMs": int(row, "created_at_ms"), "version": int(row, "version"),
                // Their names are sealed with the values.
                "fields": null,
            })
        });
        Ok(stored.collect())
    }
}

fn read_only() -> BlokError {
    let message = "This Studio only shows the connections. Change them in the project's panel.";
    bad("conflict", message.to_owned())
}

fn version(row: &Map<String, Value>) -> Value {
    json!({
        "version": int(row, "version"), "state": text(row, "state"),
        // Whether it opens, the app alone knows.
        "served": null,
        "createdBy": text(row, "created_by"), "createdAtMs": int(row, "created_at_ms"),
        "retiresAtMs": text(row, "retire_at_ms").map(|_| int(row, "retire_at_ms")),
    })
}

#[async_trait]
impl ConnectionsPanel for LookedAt {
    fn can_write(&self) -> bool {
        false
    }

    fn can_connect(&self) -> bool {
        false
    }

    fn store(&self) -> &'static str {
        match self.store {
            ConnectionStoreKind::Env => "env",
            ConnectionStoreKind::Db => "db",
            ConnectionStoreKind::Cloud => "cloud",
        }
    }

    async fn list(&self) -> Result<Vec<Value>, BlokError> {
        let given = self.given.iter().map(|(name, fields)| {
            json!({
                "name": name, "kind": "fields", "source": "env", "state": "ok",
                "stateSinceAtMs": null, "version": null, "fields": fields,
            })
        });
        let mut found: BTreeMap<String, Value> = BTreeMap::new();
        let mut accounts = accounts::status_of(&self.sql, &self.accounts).await?;
        for account in &mut accounts {
            account["source"] = json!("db");
        }
        // The last one of a name is what a step gets.
        for row in given.chain(self.stored().await?).chain(accounts) {
            found.insert(row["name"].as_str().unwrap_or_default().to_owned(), row);
        }
        Ok(found.into_values().collect())
    }

    async fn versions(&self, name: &str) -> Result<Vec<Value>, BlokError> {
        let sql = "SELECT version, state, created_by, created_at_ms, retire_at_ms
             FROM blok_secret_versions WHERE name = $1 ORDER BY version DESC";
        let rows = query(&self.sql, sql, vec![json!(name)]).await?;
        if rows.is_empty() {
            let message = format!("Connection \"{name}\" has no versions.");
            return Err(bad("not_found", message));
        }
        Ok(rows.iter().map(version).collect())
    }

    async fn reads(&self, name: &str, limit: u32) -> Result<Vec<Value>, BlokError> {
        if self.store != ConnectionStoreKind::Db && self.accounts.is_empty() {
            let message =
                "This app keeps no record of who reads its connections; the db store does.";
            return Err(bad("not_versioned", message.to_owned()));
        }
        let sql = format!(
            "SELECT * FROM blok_secret_reads WHERE name = $1 ORDER BY id DESC LIMIT {limit}"
        );
        let rows = query(&self.sql, &sql, vec![json!(name)]).await?;
        Ok(rows.iter().map(read_row).collect())
    }

    fn known(&self, provider: &str) -> Option<Value> {
        self.known.get(provider).cloned()
    }

    /// It holds no value to look for.
    fn hide(&self, _: &str, text: &str) -> String {
        text.to_owned()
    }

    async fn write(&self, _: &str, _: NewValue, _: &str) -> Result<Option<i64>, BlokError> {
        Err(read_only())
    }

    async fn remove(&self, _: &str, _: &str) -> Result<(), BlokError> {
        Err(read_only())
    }

    async fn connect(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<Connecting, BlokError> {
        Err(read_only())
    }

    async fn disconnect(&self, _: &str, _: &str) -> Result<(), BlokError> {
        Err(read_only())
    }

    async fn callback(&self, _: &BTreeMap<String, String>) -> Result<SignedIn, BlokError> {
        Err(read_only())
    }
}
