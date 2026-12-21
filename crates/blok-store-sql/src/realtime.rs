//! The Postgres realtime backplane (BLOK-137): each replica sends the events of its rooms with
//! `pg_notify` on one channel and hears every replica's (its own included) with `LISTEN`, so a
//! message published on one replica reaches the subscribers of all of them.

use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use tokio::sync::mpsc;

use crate::store::{SqlStore, map_sql_err};

/// The `LISTEN`/`NOTIFY` channel every replica of an app shares.
pub const REALTIME_CHANNEL: &str = "blok_realtime";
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

async fn forward(
    mut listener: sqlx::postgres::PgListener,
    (url, channel): (String, &'static str),
    tx: mpsc::Sender<String>,
) {
    loop {
        match listener.recv().await {
            Ok(note) => {
                if tx.send(note.payload().to_owned()).await.is_err() {
                    return;
                }
            }
            Err(err) => {
                eprintln!(
                    "blok: LISTEN {channel} lost its Postgres connection ({err}); reconnecting"
                );
                tokio::time::sleep(Duration::from_secs(1)).await;
                if tx.is_closed() {
                    return;
                }
                if let Ok(fresh) = listen(&url, channel).await {
                    listener = fresh;
                    // Wake-ups sent while it was away are lost: one empty one wakes everything.
                    if channel == blok_engine::WAKE_CHANNEL && tx.send(String::new()).await.is_err()
                    {
                        return;
                    }
                }
            }
        }
    }
}
