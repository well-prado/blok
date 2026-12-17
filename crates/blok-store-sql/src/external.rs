//! Databases other than the project's, for `db/query@1` and `db/write@1` steps that bind a `db`
//! connection (ADR 0032): one pool per URL, opened on first use and kept for the process.
//!
//! shortcut: Postgres only; MySQL needs its own driver path (the `Any` driver refuses TINYINT,
//! DECIMAL, DATETIME and JSON columns) and a server to prove it against.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{ExternalSql, SqlGateway};
use tokio::sync::Mutex;

use crate::store::SqlStore;

/// Connections per other database: a step's queries are short, and each URL is its own pool.
const POOL_SIZE: u32 = 5;

#[derive(Default)]
pub struct ExternalDatabases {
    open: Mutex<HashMap<String, Arc<SqlStore>>>,
}

impl std::fmt::Debug for ExternalDatabases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the URLs: they hold passwords.
        f.debug_struct("ExternalDatabases").finish_non_exhaustive()
    }
}

#[async_trait]
impl ExternalSql for ExternalDatabases {
    async fn gateway(&self, url: &str) -> Result<Arc<dyn SqlGateway>, BlokError> {
        let mut open = self.open.lock().await;
        if let Some(db) = open.get(url) {
            return Ok(Arc::clone(db) as Arc<dyn SqlGateway>);
        }
        if url.starts_with("mysql") {
            return Err(BlokError::new(
                "sql_url_unsupported",
                "MySQL is not reachable from db/query@1 yet; another database must be postgres://.",
                "store.sql",
                ErrorCategory::Configuration,
            ));
        }
        let db = Arc::new(SqlStore::connect_external(url, POOL_SIZE).await?);
        open.insert(url.to_owned(), Arc::clone(&db));
        Ok(db as Arc<dyn SqlGateway>)
    }
}
