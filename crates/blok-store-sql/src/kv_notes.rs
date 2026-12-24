//! `ctx.kv`'s notes to the other replicas, sent after the commit (BLOK-302), for the reason
//! [`crate::wake_send`] sends its wake-ups so: a `NOTIFY` in the write's own statement holds a lock
//! of the whole Postgres server until that commit is on disk, and writes went one at a time.
//!
//! A process that dies between a commit and its note leaves the other replicas with the value
//! before it; [`crate::kv::CACHE_MAX_AGE`] bounds how long they serve it.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::kv::KV_CHANNEL;
use crate::store::{Db, SqlStore};

/// The most notes one statement sends.
const BATCH: usize = 500;
/// How long a store that closes waits for what is still being sent.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// Notes waiting to be sent, each once. One send at a time per process: what arrives meanwhile
/// goes in the next one.
#[derive(Debug, Default)]
pub(crate) struct KvNotes(Mutex<Pending>);

#[derive(Debug, Default)]
struct Pending {
    notes: BTreeSet<String>,
    /// A task of this process is sending.
    sending: bool,
}

impl KvNotes {
    /// Sends `note` without making the caller wait. A send that fails is dropped: the other
    /// replicas' caches age out.
    pub(crate) fn send(self: &Arc<Self>, db: &Db, note: String) {
        let Ok(mut pending) = self.0.lock() else {
            return;
        };
        pending.notes.insert(note);
        if std::mem::replace(&mut pending.sending, true) {
            return;
        }
        drop(pending);
        let (this, db) = (Arc::clone(self), db.clone());
        tokio::spawn(async move {
            while let Some(notes) = this.next_batch() {
                if let Err(err) = notify(&db, &notes).await {
                    eprintln!("blok: telling other replicas of a ctx.kv write failed: {err}");
                }
            }
        });
    }

    /// Up to [`BATCH`] notes; none left, the task that asked is over.
    fn next_batch(&self) -> Option<Vec<String>> {
        let mut pending = self.0.lock().ok()?;
        let mut batch = Vec::new();
        while batch.len() < BATCH
            && let Some(note) = pending.notes.pop_first()
        {
            batch.push(note);
        }
        pending.sending = !batch.is_empty();
        (!batch.is_empty()).then_some(batch)
    }

    /// Waits, at most a second, until nothing is left to send.
    pub(crate) async fn finish(&self) {
        let sent = async {
            while self.0.lock().is_ok_and(|pending| pending.sending) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(CLOSE_WAIT, sent).await;
    }
}

/// One statement that writes nothing, so Postgres does not wait for the disk at its commit.
async fn notify(db: &Db, notes: &[String]) -> Result<(), blok_domain::BlokError> {
    let notes = serde_json::to_string(notes).unwrap_or_default();
    let mut conn = SqlStore::conn_of(db).await?;
    sqlx::query(
        "SELECT count(pg_notify($1, note)) FROM json_array_elements_text(CAST($2 AS JSON)) AS note",
    )
    .bind(KV_CHANNEL)
    .bind(notes)
    .execute(&mut *conn)
    .await
    .map_err(|e| crate::store::map_sql_err("kv notes", &e))?;
    Ok(())
}
