//! `serve --workers` (and `dev --workers`) for workflows with a `channel` trigger (ADR 0069): one
//! task each, so a long run of one delays no other.

use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{ConcurrencyLeaseStore, Engine};
use blok_http::live::LiveHost;
use blok_triggers::ChannelWorker;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Starts them; the handle ends once each let its run in flight finish after `shutdown`.
pub(crate) fn spawn_channel_workers(
    engine: &Arc<Engine>,
    leases: &Arc<dyn ConcurrencyLeaseStore>,
    host: &Arc<dyn LiveHost>,
    workflows: &[(String, Workflow)],
    owner_id: &str,
    shutdown: &watch::Receiver<bool>,
) -> JoinHandle<()> {
    let start = |(id, wf): &(String, Workflow)| {
        let trigger = wf.trigger.as_ref()?.channel.clone()?;
        let (engine, leases) = (Arc::clone(engine), Arc::clone(leases));
        let worker = ChannelWorker::new(engine, leases, (id.clone(), trigger), owner_id);
        let (host, shutdown) = (Arc::clone(host), shutdown.clone());
        Some(tokio::spawn(
            async move { worker.run(&host, shutdown).await },
        ))
    };
    let tasks: Vec<_> = workflows.iter().filter_map(start).collect();
    tokio::spawn(async move {
        for task in tasks {
            let _ = task.await;
        }
    })
}
