//! The Postgres realtime backplane (BLOK-137): each replica sends the events of its rooms with
//! `pg_notify` on one channel and hears every replica's (its own included) with `LISTEN`, so a
//! message published on one replica reaches the subscribers of all of them.

use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{Phase, freeze, rest};
use tokio::sync::{mpsc, watch};

use crate::store::{SqlStore, map_sql_err};

/// The `LISTEN`/`NOTIFY` channel every replica of an app shares.
pub const REALTIME_CHANNEL: &str = "blok_realtime";
/// Where a replica checks at boot that it hears what it sends.
const ECHO_CHANNEL: &str = "blok_echo";
const ECHO: &str = "WITH t AS MATERIALIZED (SELECT md5(random()::text || clock_timestamp()::text) AS token) SELECT token FROM t, LATERAL pg_notify($1, token)";
/// Postgres refuses a `NOTIFY` payload of 8000 bytes or more.
pub const REALTIME_MAX_BYTES: usize = 7_999;

impl SqlStore {
    /// Whether the project database is Postgres (the only one with a realtime backplane).
    pub fn is_postgres(&self) -> bool {
        self.is_postgres
    }

    /// Sends one message to every replica listening on [`REALTIME_CHANNEL`]. A message too big
    /// for `NOTIFY` fails with `realtime_message_too_large`.
    pub async fn realtime_notify(&self, message: &str) -> Result<(), BlokError> {
        if message.len() > REALTIME_MAX_BYTES {
            return Err(BlokError::new(
                "realtime_message_too_large",
                format!(
                    "A realtime event of {} bytes cannot cross replicas: Postgres NOTIFY takes at most {REALTIME_MAX_BYTES}.",
                    message.len()
                ),
                "store.sql.realtime",
                ErrorCategory::Validation,
            ));
        }
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(REALTIME_CHANNEL)
            .bind(message)
            .execute(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("realtime_notify", &e))?;
        Ok(())
    }

    /// Whether a notice sent through this pool reaches a `LISTEN` at `database_url` in time. It
    /// does not through a pooler in transaction mode, which takes the `LISTEN` without an error.
    pub async fn hears_itself(
        &self,
        database_url: &str,
        within: Duration,
    ) -> Result<bool, BlokError> {
        let _open = freeze().keep_open();
        let mut listener = listen(database_url, ECHO_CHANNEL).await?;
        let token: String = sqlx::query_scalar(ECHO)
            .bind(ECHO_CHANNEL)
            .fetch_one(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("hears_itself", &e))?;
        let echo = async {
            // Another replica that starts now sends its own token here.
            while let Ok(note) = listener.recv().await {
                if note.payload() == token {
                    return true;
                }
            }
            false
        };
        let heard = tokio::time::timeout(within, echo).await.unwrap_or(false);
        if heard {
            self.pause_news.prove();
        }
        Ok(heard)
    }
}

/// Listens on [`REALTIME_CHANNEL`] of the Postgres at `database_url` and hands every message to
/// the receiver, reconnecting (after a second) whenever the connection drops, until the
/// receiver is dropped. Fails only when the first connection cannot be made.
pub async fn realtime_listen(database_url: &str) -> Result<mpsc::Receiver<String>, BlokError> {
    listen_on(database_url, REALTIME_CHANNEL).await
}

/// Listens on `blok_wake` (CLOUD-36): the host's triggers send `runs` when a run falls due and
/// `queue` when jobs are queued. Same reconnecting behaviour as [`realtime_listen`].
pub async fn wake_listen(database_url: &str) -> Result<mpsc::Receiver<String>, BlokError> {
    listen_on(database_url, blok_engine::WAKE_CHANNEL).await
}

/// The channel the `db` connection store's trigger sends a connection's name on when one of its
/// versions changes (CLOUD-21).
pub const SECRETS_CHANNEL: &str = "blok_secrets";

/// Listens on [`SECRETS_CHANNEL`]: each message is the name of a connection to read again. Same
/// reconnecting behaviour as [`realtime_listen`].
pub async fn secrets_listen(database_url: &str) -> Result<mpsc::Receiver<String>, BlokError> {
    listen_on(database_url, SECRETS_CHANNEL).await
}

async fn listen_on(
    database_url: &str,
    channel: &'static str,
) -> Result<mpsc::Receiver<String>, BlokError> {
    let listener = listen(database_url, channel).await?;
    let (tx, rx) = mpsc::channel(1024);
    let url = database_url.to_owned();
    tokio::spawn(forward(listener, (url, channel), tx));
    Ok(rx)
}

pub(crate) async fn listen(
    database_url: &str,
    channel: &str,
) -> Result<sqlx::postgres::PgListener, BlokError> {
    let mut listener = sqlx::postgres::PgListener::connect(database_url)
        .await
        .map_err(|e| map_sql_err("listen", &e))?;
    listener
        .listen(channel)
        .await
        .map_err(|e| map_sql_err("listen", &e))?;
    Ok(listener)
}

/// What ended a wait on a `LISTEN` connection.
pub(crate) enum Heard {
    Note(sqlx::postgres::PgNotification),
    Lost(String),
    /// The process was frozen or is about to be: the connection may be gone without a word.
    Frozen,
}

/// The next message of `listener`, unless the process is frozen or thaws first.
pub(crate) async fn hear(
    listener: &mut sqlx::postgres::PgListener,
    phase: &mut watch::Receiver<Phase>,
) -> Heard {
    tokio::select! {
        // Not `recv`, which reconnects by itself and never tells that messages were missed.
        note = listener.try_recv() => match note {
            Ok(Some(note)) => Heard::Note(note),
            Ok(None) => Heard::Lost("the server closed it".to_owned()),
            Err(err) => Heard::Lost(err.to_string()),
        },
        Ok(()) = phase.changed() => Heard::Frozen,
    }
}

async fn forward(
    listener: sqlx::postgres::PgListener,
    (url, channel): (String, &'static str),
    tx: mpsc::Sender<String>,
) {
    let mut phase = freeze().watch();
    let mut open = Some((listener, freeze().keep_open()));
    loop {
        let Some((listener, _)) = open.as_mut() else {
            freeze().open().await;
            // A database that sleeps ends its sessions: opening one again would wake it for nothing.
            rest().over().await;
            if tx.is_closed() {
                return;
            }
            phase.mark_unchanged();
            match listen(&url, channel).await {
                Ok(fresh) => open = Some((fresh, freeze().keep_open())),
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
            // Wake-ups (or changed connections) sent while it was away are lost: one empty
            // message wakes everything (drops every cached connection).
            let missed = open.is_some()
                && (channel == blok_engine::WAKE_CHANNEL || channel == SECRETS_CHANNEL);
            if missed && tx.send(String::new()).await.is_err() {
                return;
            }
            continue;
        };
        match hear(listener, &mut phase).await {
            Heard::Note(note) => {
                if tx.send(note.payload().to_owned()).await.is_err() {
                    return;
                }
            }
            Heard::Frozen => open = None,
            Heard::Lost(err) => {
                if !rest().explains_a_loss() {
                    eprintln!(
                        "blok: LISTEN {channel} lost its Postgres connection ({err}); reconnecting"
                    );
                }
                open = None;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
