//! Databases other than the project's, for `db/query@1` and `db/write@1` steps that bind a `db`
//! connection (ADR 0032): one pool per URL, opened on first use and kept for the process.
//!
//! shortcut: Postgres only; MySQL needs its own driver path (the `Any` driver refuses TINYINT,
//! DECIMAL, DATETIME and JSON columns) and a server to prove it against.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, Weak};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{ExternalSql, SqlGateway};
use tokio::sync::Mutex;

use crate::store::SqlStore;

/// Connections per other database: a step's queries are short, and each URL is its own pool.
const POOL_SIZE: u32 = 5;

/// Every other database open in this process, for [`close_idle_external`].
static OPEN: std::sync::Mutex<Vec<Weak<SqlStore>>> = std::sync::Mutex::new(Vec::new());

/// Closes the idle connections to other databases, before the process is frozen; how many are
/// still in use.
pub async fn close_idle_external() -> usize {
    let open: Vec<Arc<SqlStore>> = {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|db| db.strong_count() > 0);
        open.iter().filter_map(Weak::upgrade).collect()
    };
    let mut in_use = 0;
    for db in open {
        in_use += db.close_idle().await;
    }
    in_use
}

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
        OPEN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&db));
        Ok(db as Arc<dyn SqlGateway>)
    }
}
