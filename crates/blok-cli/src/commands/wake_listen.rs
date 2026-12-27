//! `serve --workers` on Postgres listens on `blok_wake` (CLOUD-36): what the host's triggers send
//! when a run falls due or a job is queued, on any replica, wakes this replica's run claimer and
//! queue workers at once instead of at their next poll.

use std::time::Duration;

/// Stops listening when dropped.
pub(crate) struct WakeListener(tokio::task::JoinHandle<()>);

impl Drop for WakeListener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Listens when something here waits for it (`wanted`) on Postgres (`dsn`) and wake-ups are on (`BLOK_PUSH_WAKE`).
pub(crate) fn start(dsn: Option<&str>, wanted: bool) -> Option<WakeListener> {
    let dsn = dsn.filter(|_| wanted && blok_engine::wakeups().enabled())?;
    Some(WakeListener(spawn(dsn.to_owned())))
}

/// Hands each wake-up heard on the Postgres at `dsn` to this process's [`blok_engine::wakeups`],
/// connecting again (every 5 s) until it can. A reconnect wakes everything once, for what was
/// sent while it was away.
fn spawn(dsn: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match blok_store_sql::wake_listen(&dsn).await {
                Ok(mut inbox) => {
                    blok_engine::wakeups().wake("");
                    while let Some(topic) = inbox.recv().await {
                        // What was announced may fall due later than now.
                        blok_engine::rest().wake();
                        blok_engine::wakeups().wake(&topic);
                    }
                    return;
                }
                Err(err) => {
                    eprintln!(
                        "blok: workers cannot LISTEN for wake-ups yet ({err}); polling, retrying in 5 s"
                    );
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    })
}
