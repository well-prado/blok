//! blok.json `"realtime": { "backplane": "postgres" }` (BLOK-137): the realtime hub's events go
//! out through the project database's `NOTIFY`, and every replica's come back through `LISTEN`.

use std::sync::Arc;
use std::time::Duration;

use blok_server::{RealtimeBackplane, RealtimeHub};
use blok_store_sql::{SqlStore, realtime_listen};
use tokio::sync::mpsc;

use crate::project::{BlokProjectConfig, RealtimeBackplaneKind};

/// Hands each message to one task that sends them in order, so the hub never waits on the
/// database.
#[derive(Debug)]
struct PostgresPipe(mpsc::UnboundedSender<String>);

impl RealtimeBackplane for PostgresPipe {
    fn send(&self, message: String) {
        let _sent = self.0.send(message);
    }
}

/// Connects `hub` to the backplane blok.json asks for. `dsn` is the project database's URL when
/// it is Postgres; a `postgres` backplane without one stays local, with a warning.
pub(crate) fn connect(
    hub: &Arc<RealtimeHub>,
    project: &BlokProjectConfig,
    sql: &Arc<SqlStore>,
    dsn: Option<&str>,
) {
    if project.realtime.backplane != Some(RealtimeBackplaneKind::Postgres) {
        return;
    }
    let Some(dsn) = dsn.filter(|_| sql.is_postgres()) else {
        eprintln!(
            "blok: realtime backplane \"postgres\" needs a Postgres database (--db postgres://... or DATABASE_URL); rooms stay on this replica"
        );
        return;
    };
    let (tx, mut outbox) = mpsc::unbounded_channel::<String>();
    if !hub.set_backplane(Arc::new(PostgresPipe(tx))) {
        return;
    }
    let store = Arc::clone(sql);
    tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if let Err(err) = store.realtime_notify(&message).await {
                eprintln!("blok: a realtime event did not reach the other replicas: {err}");
            }
        }
    });
    tokio::spawn(listen(Arc::clone(hub), dsn.to_owned()));
}

/// Delivers what every replica sent to `hub`, connecting again (every 5 s) until it can.
async fn listen(hub: Arc<RealtimeHub>, dsn: String) {
    loop {
        match realtime_listen(&dsn).await {
            Ok(mut inbox) => {
                eprintln!(
                    "blok: realtime rooms reach every replica through Postgres LISTEN/NOTIFY"
                );
                while let Some(message) = inbox.recv().await {
                    hub.receive(&message);
                }
                return;
            }
            Err(err) => {
                eprintln!("blok: realtime backplane cannot listen yet ({err}); retrying in 5 s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}
