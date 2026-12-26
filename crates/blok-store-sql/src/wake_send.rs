//! Wake-ups sent after the commit (BLOK-298). A `NOTIFY` inside a transaction holds a lock of the
//! whole Postgres server from before its commit reaches the disk until after, so jobs queued at
//! once waited for each other's `fsync`. This process sends its own in a transaction that writes
//! nothing, once the work is committed: Postgres does not wait for the disk there. The triggers of
//! host migration 23 still notify for whoever else writes the tables (`psql`, an older replica).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use blok_engine::{SqlStatement, WAKE_CHANNEL};

use crate::store::{Db, SqlStore};

pub(crate) const RUNS: u8 = 1;
pub(crate) const QUEUE: u8 = 2;
pub(crate) const STREAMS: u8 = 4;
/// The triggers' own condition: a row due within a second is worth a wake-up.
const NEAR_MS: u64 = 1000;
/// How long a store that closes waits for what is still being sent.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// What a connection sets so the triggers leave the wake-ups to this process.
pub(crate) const HOST_SENDS: &str = "SET blok.wakes = 'host'";

/// Work to announce: kinds, and the queues of the jobs whose queue is known.
#[derive(Debug, Default)]
pub(crate) struct Queued {
    /// [`QUEUE`] here is a job on a queue nobody named: every queue's workers look.
    kinds: u8,
    queues: BTreeSet<String>,
}

impl Queued {
    /// A job on `queue`.
    pub(crate) fn on(queue: &str) -> Self {
        Self {
            kinds: 0,
            queues: BTreeSet::from([queue.to_owned()]),
        }
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.kinds |= other.kinds;
        self.queues.extend(other.queues);
    }

    fn is_empty(&self) -> bool {
        self.kinds == 0 && self.queues.is_empty()
    }

    /// Wakes this process's own queue workers.
    fn wake_queues_here(&self) {
        if self.kinds & QUEUE != 0 {
            return blok_engine::wakeups().wake_queues();
        }
        for queue in &self.queues {
            blok_engine::wakeups().wake_queue(queue);
        }
    }

    fn topics(self) -> Vec<String> {
        let all = self.kinds & QUEUE != 0;
        let kinds = [(RUNS, "runs"), (QUEUE, "queue"), (STREAMS, "streams")];
        let kinds = kinds.into_iter().filter(|(kind, _)| self.kinds & kind != 0);
        let mut topics: Vec<String> = kinds.map(|(_, topic)| topic.to_owned()).collect();
        if !all {
            let wakeups = blok_engine::wakeups();
            topics.extend(self.queues.iter().map(|queue| wakeups.queue_topic(queue)));
        }
        topics
    }
}

/// The work waiting to be announced. One send at a time per process: what arrives meanwhile goes in
/// the next one, so a burst of jobs costs a few notifications.
#[derive(Debug, Default)]
pub(crate) struct WakeSender {
    state: Arc<Mutex<Pending>>,
}

#[derive(Debug, Default)]
struct Pending {
    /// A task of this process is sending.
    sending: bool,
    work: Queued,
}

fn pending(state: &Mutex<Pending>) -> MutexGuard<'_, Pending> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WakeSender {
    /// Announces `work` to every replica, without making the caller wait. A send that fails is
    /// dropped: the workers' poll finds the work.
    fn send(&self, db: &Db, work: Queued) {
        {
            let mut pending = pending(&self.state);
            pending.work.add(work);
            if std::mem::replace(&mut pending.sending, true) {
                return;
            }
        }
        let (state, db) = (Arc::clone(&self.state), db.clone());
        tokio::spawn(async move {
            while let Some(work) = next_work(&state) {
                let _ = notify(&db, work.topics()).await;
            }
        });
    }

    /// Waits, at most a second, until nothing is left to send.
    pub(crate) async fn finish(&self) {
        let sent = async {
            while pending(&self.state).sending {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(CLOSE_WAIT, sent).await;
    }
}

/// What arrived since the last send; with nothing, the sending is over.
fn next_work(state: &Mutex<Pending>) -> Option<Queued> {
    let mut pending = pending(state);
    if pending.work.is_empty() {
        pending.sending = false;
        return None;
    }
    Some(std::mem::take(&mut pending.work))
}

/// One statement, whatever the number of queues.
async fn notify(db: &Db, topics: Vec<String>) -> Result<(), blok_domain::BlokError> {
    let mut conn = SqlStore::conn_of(db).await?;
    // `pg_notify` returns void, which the driver cannot read: it goes in the FROM.
    sqlx::query(
        "SELECT 1 FROM json_array_elements_text(CAST($2 AS JSON)) AS t(topic),
             LATERAL pg_notify($1, t.topic)",
    )
    .bind(WAKE_CHANNEL)
    .bind(serde_json::json!(topics).to_string())
    .execute(&mut *conn)
    .await
    .map_err(|e| crate::store::map_sql_err("wake", &e))?;
    Ok(())
}

impl SqlStore {
    /// Tells every replica that committed work of these `kinds` waits.
    pub(crate) fn announce(&self, kinds: u8) {
        self.announce_all(Queued {
            kinds,
            queues: BTreeSet::new(),
        });
    }

    /// Wakes this process's workers of the queues that committed work waits on, and tells the other
    /// replicas. Only a project database on Postgres has any; another database of the app
    /// ([`Self::connect_external`]) has no workers at all.
    pub(crate) fn announce_all(&self, work: Queued) {
        if work.is_empty() {
            return;
        }
        if self.wakes.is_some() || !self.is_postgres {
            work.wake_queues_here();
        }
        if let Some(wakes) = &self.wakes {
            wakes.send(&self.db, work);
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
pub(crate) fn queued_by(statements: &[SqlStatement]) -> Queued {
    let mut queued = Queued::default();
    for statement in statements {
        let kinds = kinds_in(&statement.sql);
        match queue_in(statement).filter(|_| kinds & QUEUE != 0) {
            Some(queue) => {
                queued.kinds |= kinds & !QUEUE;
                queued.queues.insert(queue);
            }
            None => queued.kinds |= kinds,
        }
    }
    queued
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

/// The queue of the one job a plain `INSERT INTO blok_dispatch (.., queue, ..) VALUES (.., $n, ..)`
/// adds; `None` for any other way of writing it, whose queue is not guessed.
fn queue_in(statement: &SqlStatement) -> Option<String> {
    let sql = statement.sql.to_ascii_lowercase();
    let mut inserts = sql.split("into blok_dispatch");
    let (_, rest) = (inserts.next()?, inserts.next()?);
    if inserts.next().is_some() {
        return None;
    }
    let (columns, rest) = rest.trim_start().strip_prefix('(')?.split_once(')')?;
    let at = columns.split(',').position(|c| c.trim() == "queue")?;
    let values = rest.trim_start().strip_prefix("values")?.trim_start();
    let compact: String = values.split_whitespace().collect();
    // More rows, or a value that is not a plain one before the queue's.
    if compact.contains("),(") {
        return None;
    }
    let mut before = compact.strip_prefix('(')?.split(',');
    let value = before.nth(at)?;
    if compact
        .split(',')
        .take(at)
        .any(|v| v.trim_start_matches('(').contains(['(', '\'']))
    {
        return None;
    }
    let value = value.split(')').next()?;
    let n: usize = value.strip_prefix('$')?.parse().ok()?;
    let queue = statement.params.get(n.checked_sub(1)?)?.as_str()?;
    Some(queue.to_owned())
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

    #[test]
    fn a_plain_insert_names_its_queue() {
        let named = |sql: &str| {
            let statement = SqlStatement {
                sql: sql.to_owned(),
                params: vec![serde_json::json!("j1"), serde_json::json!("mail")],
                expect: None,
            };
            let queued = queued_by(&[statement]);
            (queued.kinds, queued.queues.into_iter().next())
        };
        let mail = (0, Some("mail".to_owned()));
        let any = (QUEUE, None);
        let into = "INSERT INTO blok_dispatch";
        assert_eq!(
            named(&format!(
                "{into} (id, queue, n) VALUES ($1, $2, COALESCE(1, 2))"
            )),
            mail
        );
        assert_eq!(
            named(&format!(
                "{into}\n (id, queue)\n VALUES ($1, $2) ON CONFLICT (id) DO NOTHING"
            )),
            mail
        );
        assert_eq!(
            named(&format!("{into} (id, queue) VALUES ($1, 'mail')")),
            any
        );
        assert_eq!(
            named(&format!("{into} (id, queue) VALUES ($1, $2), ($1, 'b')")),
            any
        );
        assert_eq!(
            named(&format!(
                "{into} (id, queue) VALUES (COALESCE($1, $2), 'b')"
            )),
            any
        );
        assert_eq!(named(&format!("{into} (id, queue) SELECT $1, $2")), any);
        assert_eq!(named(&format!("{into} VALUES ($1, $2)")), any);
        assert_eq!(named("SELECT $1, $2 FROM blok_dispatch"), (0, None));
    }
}
