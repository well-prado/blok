//! What keeps the store whole while nobody asks: repairs, the scrub, and the collection of blobs
//! nothing refers to.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cluster::Cluster;
use crate::index::{Change, ObjectIndex};
use crate::model::BlobRecord;
use crate::{StoreError, now_ms};

const PAGE: u32 = 500;
/// How long until a repair that could not be done is tried again.
const RETRY_MS: i64 = 60_000;

/// How often each job runs.
#[derive(Debug, Clone)]
pub struct Schedule {
    pub repair_every: Duration,
    pub collect_every: Duration,
    /// A blob nothing refers to is deleted this long after it was last written. It is also how
    /// long a download of a replaced object can go on.
    pub unused_after: Duration,
    /// A multipart upload is given up this long after it started.
    pub upload_expires: Duration,
    /// Every copy of every blob is read and checked once in this time.
    pub scrub_every: Duration,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            repair_every: Duration::from_secs(5),
            collect_every: Duration::from_hours(1),
            unused_after: Duration::from_hours(24),
            upload_expires: Duration::from_hours(7 * 24),
            scrub_every: Duration::from_hours(7 * 24),
        }
    }
}

/// What a pass over the blobs found and did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Report {
    pub checked: u64,
    /// Blobs that had fewer whole copies than they should.
    pub broken: u64,
    pub repaired: u64,
}

#[derive(Debug, Clone)]
pub struct Maintenance {
    pub index: Arc<dyn ObjectIndex>,
    pub cluster: Arc<Cluster>,
}

fn before(age: Duration) -> i64 {
    now_ms().saturating_sub(i64::try_from(age.as_millis()).unwrap_or(i64::MAX))
}

impl Maintenance {
    /// Repairs one blob and records how it went. Says whether it is whole.
    async fn repair(&self, record: &BlobRecord, deep: bool) -> Result<bool, StoreError> {
        let done = self
            .cluster
            .repair(&record.blob, &record.placement, deep)
            .await?;
        let retry = done.is_none().then(|| now_ms() + RETRY_MS);
        if done.is_none() || record.needs_repair || done.as_ref() != Some(&record.placement) {
            self.index
                .set_repair(&record.blob, done.as_deref(), retry)
                .await?;
        }
        Ok(done.is_some())
    }

    /// Repairs what is due. Answers how many blobs are whole again.
    pub async fn repair_due(&self) -> Result<u64, StoreError> {
        let mut whole = 0;
        for record in self.index.repairs_due(now_ms(), PAGE).await? {
            // Deep: a copy may be there and not be whole.
            if self.repair(&record, true).await? {
                whole += 1;
            }
        }
        Ok(whole)
    }

    /// Checks one page of blobs after `after`; answers the last name, `None` at the end. A blob
    /// that is not whole is repaired at once. Not `deep`: only that the copies are there.
    pub async fn scrub_page(
        &self,
        after: &str,
        deep: bool,
        rest: impl AsyncFn(Duration),
        report: &mut Report,
    ) -> Result<Option<String>, StoreError> {
        let page = self.index.blobs(after, PAGE).await?;
        for record in &page {
            let start = Instant::now();
            let repaired = self.cluster.metrics.repaired.load(Ordering::Relaxed);
            let whole = self.repair(record, deep).await?;
            report.checked += 1;
            if deep {
                let scrubbed = &self.cluster.metrics.scrubbed;
                scrubbed.fetch_add(1, Ordering::Relaxed);
            }
            if !whole || self.cluster.metrics.repaired.load(Ordering::Relaxed) > repaired {
                report.broken += 1;
                report.repaired += u64::from(whole);
            }
            rest(start.elapsed()).await;
        }
        Ok(page.last().map(|r| r.blob.clone()))
    }

    /// Reads and checks every copy of every blob now, repairing what is broken.
    pub async fn scrub(&self, deep: bool) -> Result<Report, StoreError> {
        let (mut report, mut after) = (Report::default(), String::new());
        while let Some(last) = self
            .scrub_page(&after, deep, async |_| (), &mut report)
            .await?
        {
            after = last;
        }
        Ok(report)
    }

    /// Gives up old uploads and deletes the blobs nothing refers to. Answers how many blobs.
    pub async fn collect(&self, schedule: &Schedule) -> Result<u64, StoreError> {
        loop {
            let stale = self
                .index
                .stale_uploads(before(schedule.upload_expires), PAGE)
                .await?;
            if stale.is_empty() {
                break;
            }
            let aborts: Vec<Change> = stale.into_iter().map(Change::AbortUpload).collect();
            self.index.apply(&aborts).await?;
        }
        let cutoff = before(schedule.unused_after);
        let mut deleted = 0;
        loop {
            let unused = self.index.forget_unused(cutoff, PAGE).await?;
            for record in &unused {
                self.delete(&record.blob, cutoff).await;
            }
            deleted += unused.len() as u64;
            if unused.len() < PAGE as usize {
                break;
            }
        }
        deleted += self.collect_strays(cutoff).await?;
        let collected = &self.cluster.metrics.collected;
        collected.fetch_add(deleted, Ordering::Relaxed);
        Ok(deleted)
    }

    /// Deletes every copy written before `cutoff`. A copy that stays is found as a stray later.
    async fn delete(&self, blob: &str, cutoff: i64) {
        for member in self.cluster.members() {
            if let Err(e) = member.replica.remove(blob, cutoff).await {
                tracing::warn!(replica = %member.name, blob, error = %e, "unused blob not deleted");
            }
        }
    }

    /// Files the index knows nothing of: a crash came between writing a blob and committing it.
    async fn collect_strays(&self, cutoff: i64) -> Result<u64, StoreError> {
        let mut deleted = 0;
        for member in self.cluster.members() {
            let mut after = String::new();
            // A member that is down is looked at the next time.
            while let Ok(found) = member.replica.list(&after, PAGE as usize).await {
                let Some(last) = found.last() else { break };
                after.clone_from(&last.blob);
                for file in found.iter().filter(|f| f.written_ms < cutoff) {
                    if self.index.blob(&file.blob).await?.is_none()
                        && member.replica.remove(&file.blob, cutoff).await?
                    {
                        deleted += 1;
                    }
                }
            }
        }
        Ok(deleted)
    }

    /// Runs the jobs until the task is dropped. `state` keeps how far the scrub is.
    pub async fn run(self, schedule: Schedule, state: PathBuf) {
        // Members were added or taken away while the store was stopped: every blob is looked for
        // once, without reading it.
        let placement = self.clone();
        let jobs = (self.clone(), self.clone(), self);
        tokio::join!(
            async move {
                match placement.scrub(false).await {
                    Ok(report) if report.broken > 0 => {
                        tracing::warn!(?report, "objects were missing copies");
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "object placement check"),
                }
            },
            async move {
                loop {
                    jobs.0.cluster.refresh().await;
                    if let Err(e) = jobs.0.repair_due().await {
                        tracing::warn!(error = %e, "object repair");
                    }
                    tokio::time::sleep(schedule.repair_every).await;
                }
            },
            async {
                loop {
                    tokio::time::sleep(schedule.collect_every).await;
                    if let Err(e) = jobs.1.collect(&schedule).await {
                        tracing::warn!(error = %e, "object collection");
                    }
                }
            },
            jobs.2.scrub_forever(schedule.scrub_every, &state),
        );
    }

    async fn scrub_forever(&self, every: Duration, state: &Path) {
        let mut progress = Progress::load(state);
        loop {
            if progress.after.is_empty() && progress.started_ms > before(every) {
                tokio::time::sleep(Duration::from_mins(1)).await;
                continue;
            }
            if progress.after.is_empty() {
                progress = Progress {
                    started_ms: now_ms(),
                    ..Progress::default()
                };
            }
            if let Err(e) = self.scrub_on(&mut progress).await {
                tracing::warn!(error = %e, "object scrub");
                tokio::time::sleep(Duration::from_mins(1)).await;
            }
            progress.save(state);
        }
    }

    /// The scrub's next page.
    async fn scrub_on(&self, progress: &mut Progress) -> Result<(), StoreError> {
        // Idle nine times as long as it reads: the disks are for the requests.
        let rest = async |spent: Duration| tokio::time::sleep(spent * 9).await;
        let page = self
            .scrub_page(&progress.after, true, rest, &mut progress.report)
            .await?;
        if page.is_none() {
            let report = progress.report;
            tracing::info!(?report, "object scrub done");
        }
        progress.after = page.unwrap_or_default();
        Ok(())
    }
}

/// How far the scrub is, so that a restart goes on where it was.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Progress {
    started_ms: i64,
    /// Empty: the pass is over.
    after: String,
    #[serde(skip)]
    report: Report,
}

impl Progress {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    /// Losing it only means a scrub from the start.
    fn save(&self, path: &Path) {
        if let Ok(raw) = serde_json::to_vec(self)
            && let Err(e) = std::fs::write(path, raw)
        {
            tracing::warn!(error = %e, "object scrub state");
        }
    }
}
