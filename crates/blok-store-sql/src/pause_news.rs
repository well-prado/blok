//! How a replica hears that a workflow was paused or resumed on another (BLOK-673): the change and
//! its notice on [`KV_CHANNEL`] are one transaction, so no change is committed without it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use blok_domain::BlokError;

use crate::kv::KV_CHANNEL;
use crate::store::{SqlStore, map_sql_err};

/// The kind of the notice. A replica of an older BLOK, which does not know it, reads the pauses
/// every 2 s.
pub(crate) const PAUSES_KIND: &str = "b";

/// What this replica heard.
#[derive(Debug, Default)]
pub(crate) struct PauseNews {
    /// The `LISTEN` connection is open.
    listens: AtomicBool,
    /// A notice sent through the pool did reach a `LISTEN`: a pooler in transaction mode takes the
    /// `LISTEN` and passes nothing on.
    proven: AtomicBool,
    changes: AtomicU64,
}

impl PauseNews {
    /// The connection opened or was lost: changes in between were not heard of.
    pub(crate) fn listens(&self, open: bool) {
        self.heard();
        self.listens.store(open, Ordering::Release);
    }

    pub(crate) fn heard(&self) {
        self.changes.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn prove(&self) {
        self.proven.store(true, Ordering::Release);
    }

    pub(crate) fn changes(&self) -> Option<u64> {
        let sure = self.listens.load(Ordering::Acquire) && self.proven.load(Ordering::Acquire);
        sure.then(|| self.changes.load(Ordering::Acquire))
    }
}

/// Tells every replica, once the transaction on `conn` commits.
pub(crate) async fn tell(conn: &mut sqlx::AnyConnection) -> Result<(), BlokError> {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(KV_CHANNEL)
        .bind(format!("{PAUSES_KIND} - -"))
        .execute(conn)
        .await
        .map(drop)
        .map_err(|e| map_sql_err("pauses.tell", &e))
}

impl SqlStore {
    /// Whether a change of `namespace` is told to the other replicas.
    pub(crate) fn tells(&self, namespace: &str) -> bool {
        self.is_postgres && namespace == blok_engine::PAUSES
    }
}
