//! Wake-ups sent after the commit (BLOK-298). A `NOTIFY` inside a transaction holds a lock of the
//! whole Postgres server from before its commit reaches the disk until after, so jobs queued at
//! once waited for each other's `fsync`. This process sends its own in a transaction that writes
//! nothing, once the work is committed: Postgres does not wait for the disk there. The triggers of
//! host migration 23 still notify for whoever else writes the tables (`psql`, an older replica).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use blok_engine::{SqlStatement, WAKE_CHANNEL};

use crate::store::{Db, SqlStore};

pub(crate) const RUNS: u8 = 1;
pub(crate) const QUEUE: u8 = 2;
pub(crate) const STREAMS: u8 = 4;
/// A task of this process is sending.
const SENDING: u8 = 128;
/// The triggers' own condition: a row due within a second is worth a wake-up.
const NEAR_MS: u64 = 1000;
/// How long a store that closes waits for what is still being sent.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// What a connection sets so the triggers leave the wake-ups to this process.
pub(crate) const HOST_SENDS: &str = "SET blok.wakes = 'host'";

/// The kinds of work waiting to be announced. One send at a time per process: what arrives
/// meanwhile goes in the next one, so a burst of jobs costs a few notifications.
#[derive(Debug, Default)]
pub(crate) struct WakeSender {
    state: Arc<AtomicU8>,
}

impl WakeSender {
    /// Announces `kinds` to every replica, without making the caller wait. A send that fails is
    /// dropped: the workers' poll finds the work.
    fn send(&self, db: &Db, kinds: u8) {
        if self.state.fetch_or(kinds | SENDING, Ordering::AcqRel) & SENDING != 0 {
            return;
        }
        let (state, db) = (Arc::clone(&self.state), db.clone());
        tokio::spawn(async move {
            loop {
                let kinds = state.swap(SENDING, Ordering::AcqRel) & !SENDING;
                if kinds != 0 {
                    let _ = notify(&db, kinds).await;
                } else if state
                    .compare_exchange(SENDING, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return;
                }
            }
        });
    }

    /// Waits, at most a second, until nothing is left to send.
    pub(crate) async fn finish(&self) {
        let sent = async {
            while self.state.load(Ordering::Acquire) != 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(CLOSE_WAIT, sent).await;
    }
}

async fn notify(db: &Db, kinds: u8) -> Result<(), blok_domain::BlokError> {
    let mut conn = SqlStore::conn_of(db).await?;
    for (kind, topic) in [(RUNS, "runs"), (QUEUE, "queue"), (STREAMS, "streams")] {
        if kinds & kind != 0 {
            sqlx::query("SELECT 1 FROM pg_notify($1, $2)")
                .bind(WAKE_CHANNEL)
                .bind(topic)
                .execute(&mut *conn)
                .await
                .map_err(|e| crate::store::map_sql_err("wake", &e))?;
        }
    }
    Ok(())
}

impl SqlStore {
    /// Tells every replica that committed work of these `kinds` waits. Only a project database on
    /// Postgres has other replicas to tell.
    pub(crate) fn announce(&self, kinds: u8) {
        if let (Some(wakes), true) = (&self.wakes, kinds != 0) {
            wakes.send(&self.db, kinds);
        }
    }

    /// [`Self::announce`] for a run that nobody holds and that falls due at `next_at_ms`.
    pub(crate) fn announce_run(&self, next_at_ms: Option<u64>) {
        if next_at_ms.is_some_and(|at| at <= crate::store::now_ms().saturating_add(NEAR_MS)) {
            self.announce(RUNS);
        }
    }
}

/// The work a node's own statements may have queued: `queue/enqueue@1`, `stream/append@1`, or a
/// handler that writes BLOK's tables. shortcut: read from the text, so a wake-up too many is
/// possible and a job queued inside an SQL function waits for the poll.
pub(crate) fn queued_by(statements: &[SqlStatement]) -> u8 {
    statements
        .iter()
        .map(|s| kinds_in(&s.sql))
        .fold(0, |a, b| a | b)
}

fn kinds_in(sql: &str) -> u8 {
    if !sql.contains("blok_") {
        return 0;
    }
    let sql = sql.to_ascii_lowercase();
    let inserts = sql.contains("insert");
    let kind = |on: bool, table: &str, kind: u8| {
        if on && sql.contains(table) { kind } else { 0 }
    };
    kind(inserts, "blok_dispatch", QUEUE)
        | kind(inserts, "blok_stream_records", STREAMS)
        | kind(inserts || sql.contains("update"), "blok_runs", RUNS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_write_to_a_work_table_wakes() {
        assert_eq!(
            kinds_in("insert INTO blok_dispatch (id) VALUES ($1)"),
            QUEUE
        );
        assert_eq!(kinds_in("UPDATE blok_runs SET next_at_ms = 1"), RUNS);
        assert_eq!(
            kinds_in("INSERT INTO blok_stream_records SELECT 1"),
            STREAMS
        );
        assert_eq!(kinds_in("SELECT * FROM blok_dispatch"), 0);
        assert_eq!(kinds_in("INSERT INTO orders VALUES (1)"), 0);
    }
}
