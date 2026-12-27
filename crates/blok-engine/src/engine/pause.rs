//! Pausing a workflow (BLOK-448): its trigger starts nothing until somebody resumes it, on every
//! replica and after a restart. Runs already open go on to their end, and so does a run of another
//! workflow that calls it as a step.
//!
//! A pause is one row of the host's metadata store. Each process remembers the rows it read for
//! [`FRESH`], so a pause holds everywhere within that time and a request reads the database at
//! most once in it. A process that hears of every change ([`StudioMetadataStore::pauses_heard`])
//! goes on with what it read until it hears of one, and no request waits for the database: it reads
//! them again behind a request, in case what it listens on went away in silence.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use blok_domain::{BlokError, ErrorCategory, Trigger};
use serde::Serialize;
use serde_json::json;

use super::Engine;
use crate::freeze::freeze;
use crate::ports::{MetadataRecord, StudioMetadataStore};
use crate::rest::rest;
use crate::wake::wakeups;

/// What a paused workflow's route and tool answer.
pub const CODE_WORKFLOW_PAUSED: &str = "workflow_paused";
/// Where each cron's last handled tick is kept, by workflow id.
pub const CRON_MARKS: &str = "blok.cron";
/// Where the pauses are kept, by workflow id.
pub const PAUSES: &str = "blok.pauses";
/// The queues nobody takes jobs from, as all their workflows are paused: their jobs wake no
/// sleeping app (`SqlStore::next_wake_ms` reads it).
pub const PAUSED_QUEUES: &str = "blok.pauses.queues";
/// How long what a process read holds.
const FRESH: Duration = Duration::from_secs(2);
/// What is older is not served while somebody else reads.
const TOO_OLD: Duration = Duration::from_secs(10);
/// Nor is what is older than this, though no change was heard of.
const UNHEARD: Duration = Duration::from_mins(5);
/// A database that does not answer holds no request for longer.
const READ_TIME: Duration = Duration::from_secs(1);

/// Who paused a workflow, when and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pause {
    pub workflow: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub since_ms: u64,
}

type ById = Arc<BTreeMap<String, Pause>>;

#[derive(Default)]
struct Seen {
    pauses: ById,
    /// When they were read, and the thaw that was after: another replica may have changed any
    /// while this process was frozen.
    read: Option<(Instant, u64)>,
    /// What [`StudioMetadataStore::pauses_heard`] said before they were read.
    heard: Option<u64>,
}

/// What is known of the pauses without asking the database.
struct Known {
    pauses: ById,
    /// How long ago they were read; `None` when that no longer counts.
    age: Option<Duration>,
    /// Whether a change since then would have been heard of, and none was.
    unchanged: bool,
}

impl Known {
    fn is_fresh(&self) -> bool {
        self.age.is_some_and(|age| age < FRESH)
    }
}

/// The pauses of one engine's workflows.
pub(super) struct Pauses {
    store: Arc<dyn StudioMetadataStore>,
    seen: RwLock<Seen>,
    reading: tokio::sync::Mutex<()>,
}

impl Pauses {
    pub(super) fn new(store: Arc<dyn StudioMetadataStore>) -> Self {
        Self {
            store,
            seen: RwLock::default(),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    fn seen(&self) -> Known {
        let seen = self.seen.read().unwrap_or_else(PoisonError::into_inner);
        let thaws = freeze().thaws();
        let read = seen.read.filter(|(_, thaw)| *thaw == thaws);
        let heard = self.store.pauses_heard();
        // A change heard of makes them old at once.
        let changed = heard.is_some() && seen.heard.is_some() && heard != seen.heard;
        Known {
            pauses: Arc::clone(&seen.pauses),
            age: read.filter(|_| !changed).map(|(at, _)| at.elapsed()),
            unchanged: heard.is_some() && heard == seen.heard,
        }
    }

    /// The pauses now. A database left alone is not asked, unless others may be on it meanwhile.
    async fn now(self: &Arc<Self>) -> ById {
        let known = self.seen();
        let rested = known.age.is_some() && rest().is_resting() && !rest().is_shared();
        if rested || known.is_fresh() {
            return known.pauses;
        }
        if known.unchanged && known.age.is_some_and(|age| age < UNHEARD) {
            self.read_behind();
            return known.pauses;
        }
        let _reading = if known.age.is_some_and(|age| age < TOO_OLD) {
            match self.reading.try_lock() {
                Ok(held) => held,
                Err(_) => return known.pauses,
            }
        } else {
            self.reading.lock().await
        };
        let known = self.seen();
        if known.is_fresh() {
            return known.pauses;
        }
        self.read_in_time().await.unwrap_or(known.pauses)
    }

    /// Reads them again while the request that asked goes on, unless somebody does already.
    fn read_behind(self: &Arc<Self>) {
        if self.reading.try_lock().is_err() {
            return;
        }
        let this = Arc::clone(self);
        // The request may end first: the process is not to be frozen meanwhile.
        let work = freeze().work();
        tokio::spawn(async move {
            let _work = work;
            if let Ok(_reading) = this.reading.try_lock()
                && !this.seen().is_fresh()
            {
                this.read_in_time().await;
            }
        });
    }

    /// Reads them, or says why it could not and keeps what it had for [`FRESH`] more.
    async fn read_in_time(&self) -> Option<ById> {
        let read = tokio::time::timeout(READ_TIME, rest().looking(self.read())).await;
        let why = match read {
            Ok(Ok(pauses)) => return Some(pauses),
            Ok(Err(err)) => err.message,
            Err(_) => "the database did not answer in time".to_owned(),
        };
        eprintln!("[blok] paused workflows not read: {why}. The last ones read still hold.");
        self.keep(self.seen().pauses, None);
        None
    }

    async fn read(&self) -> Result<ById, BlokError> {
        // Before the read: a change heard of while it runs may not be in it.
        let heard = self.store.pauses_heard();
        let records = self.store.list(PAUSES).await?;
        let pauses = records.into_iter().map(|record| {
            let text = |key: &str| record.value[key].as_str().map(str::to_owned);
            let pause = Pause {
                by: text("by"),
                reason: text("reason"),
                since_ms: record.updated_at_ms,
                workflow: record.key,
            };
            (pause.workflow.clone(), pause)
        });
        let pauses: ById = Arc::new(pauses.collect());
        self.keep(Arc::clone(&pauses), heard);
        Ok(pauses)
    }

    fn keep(&self, pauses: ById, heard: Option<u64>) {
        let mut seen = self.seen.write().unwrap_or_else(PoisonError::into_inner);
        seen.pauses = pauses;
        seen.read = Some((Instant::now(), freeze().thaws()));
        seen.heard = heard;
    }

    async fn put(
        &self,
        namespace: &str,
        key: &str,
        value: serde_json::Value,
        now: u64,
    ) -> Result<(), BlokError> {
        let record = MetadataRecord {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
            value,
            updated_at_ms: now,
        };
        self.store.put(&record).await
    }
}

fn no_store() -> BlokError {
    BlokError::new(
        "metadata_store_not_configured",
        "This server keeps no pauses: it has no database.",
        "engine",
        ErrorCategory::Configuration,
    )
}

impl Engine {
    /// Whether `workflow`'s trigger may start nothing now.
    pub async fn is_paused(&self, workflow: &str) -> bool {
        match &self.pauses {
            Some(pauses) => pauses.now().await.contains_key(workflow),
            None => false,
        }
    }

    /// Fails with [`CODE_WORKFLOW_PAUSED`] while `workflow` is paused.
    pub async fn refuse_paused(&self, workflow: &str) -> Result<(), BlokError> {
        if self.is_paused(workflow).await {
            return Err(BlokError::new(
                CODE_WORKFLOW_PAUSED,
                "This is paused for now. Try again later.",
                workflow,
                ErrorCategory::Dependency,
            ));
        }
        Ok(())
    }

    /// Every paused workflow, as the database has them.
    pub async fn paused(&self) -> Result<Vec<Pause>, BlokError> {
        let Some(pauses) = &self.pauses else {
            return Ok(Vec::new());
        };
        Ok(pauses.read().await?.values().cloned().collect())
    }

    /// Pauses `workflow`; one that is paused already keeps who did it first.
    pub async fn pause(
        &self,
        workflow: &str,
        by: Option<String>,
        reason: Option<String>,
    ) -> Result<Pause, BlokError> {
        let pauses = self.pauses.as_ref().ok_or_else(no_store)?;
        if let Some(pause) = pauses.read().await?.get(workflow) {
            return Ok(pause.clone());
        }
        let now = self.clock.now_ms();
        let value = json!({ "by": by, "reason": reason });
        pauses.put(PAUSES, workflow, value, now).await?;
        let all = pauses.read().await?;
        self.mark_queue(pauses, workflow, &all).await?;
        Ok(Pause {
            workflow: workflow.to_owned(),
            by,
            reason,
            since_ms: now,
        })
    }

    /// Lets `workflow` start again; whether it was paused. What a queue or a stream kept runs now;
    /// a cron goes on from its next time, and does not make up for those that passed.
    pub async fn resume(&self, workflow: &str) -> Result<bool, BlokError> {
        let pauses = self.pauses.as_ref().ok_or_else(no_store)?;
        if !pauses.read().await?.contains_key(workflow) {
            return Ok(false);
        }
        let now = self.clock.now_ms();
        let trigger = self.trigger_of(workflow);
        if trigger.is_some_and(|trigger| trigger.cron.is_some()) {
            // Before the pause ends, so no replica finds the mark of before it.
            let value = json!({ "throughMs": now });
            pauses.put(CRON_MARKS, workflow, value, now).await?;
        }
        pauses.store.delete(PAUSES, workflow).await?;
        let all = pauses.read().await?;
        self.mark_queue(pauses, workflow, &all).await?;
        if let Some(queue) = trigger.and_then(|trigger| trigger.queue.as_ref()) {
            wakeups().wake_queue(&queue.name);
        }
        wakeups().wake_streams();
        Ok(true)
    }

    fn trigger_of(&self, workflow: &str) -> Option<&Trigger> {
        self.workflow(workflow)?.trigger.as_ref()
    }

    /// Notes whether anybody still takes jobs from the queue of `workflow`.
    async fn mark_queue(
        &self,
        pauses: &Pauses,
        workflow: &str,
        all: &BTreeMap<String, Pause>,
    ) -> Result<(), BlokError> {
        let queue_of = |id: &str| Some(self.trigger_of(id)?.queue.as_ref()?.name.as_str());
        let Some(queue) = queue_of(workflow) else {
            return Ok(());
        };
        let mut takers = self.plans.keys().filter(|id| queue_of(id) == Some(queue));
        if takers.all(|id| all.contains_key(id)) {
            let now = self.clock.now_ms();
            return pauses.put(PAUSED_QUEUES, queue, json!({}), now).await;
        }
        pauses.store.delete(PAUSED_QUEUES, queue).await.map(drop)
    }
}
