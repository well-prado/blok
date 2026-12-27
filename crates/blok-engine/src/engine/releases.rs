//! Running a workflow once for each published version (`trigger.release`, ADR 0082). The run's id
//! names the version and the workflow, so of the replicas that start together one starts it, and
//! it is a durable run: a retry, a crash and Studio treat it as any other. What ran is kept apart
//! from the runs, which are deleted with age.

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::Engine;
use crate::ports::{MetadataRecord, RunJournal, RunRecord, StudioMetadataStore};

/// Where the versions each workflow ran for are kept: one record for each, `<workflow>#<version>`.
pub const RELEASES: &str = "blok.release";
/// Versions remembered for each workflow: an older one, published again, runs again.
const KEPT: usize = 200;

impl Engine {
    /// Starts the workflows that have not run for `version` yet; returns how many runs it
    /// started. Calling it again, here or on another replica, starts none.
    pub async fn start_releases(
        &self,
        marks: &dyn StudioMetadataStore,
        version: &str,
    ) -> Result<usize, BlokError> {
        let on_release = |id: &&String| {
            let trigger = self.workflow(id).and_then(|wf| wf.trigger.as_ref());
            trigger.is_some_and(|trigger| trigger.release.is_some())
        };
        let ids: Vec<&String> = self.plans.keys().filter(on_release).collect();
        let Some(journal) = self.journal.as_ref().filter(|_| !ids.is_empty()) else {
            return Ok(0);
        };
        let all = marks.list(RELEASES).await?;
        let now = self.clock.now_ms();
        let mut started = 0;
        for id in ids {
            let mut ran: Vec<&MetadataRecord> = all
                .iter()
                .filter(|mark| mark.value["workflow"] == **id)
                .collect();
            if ran.iter().any(|mark| mark.value["version"] == version) {
                continue;
            }
            // Not marked: it runs for this version at the first start after somebody resumed it.
            if self.is_paused(id).await {
                continue;
            }
            ran.sort_by_key(|mark| std::cmp::Reverse(mark.updated_at_ms));
            let previous = ran
                .first()
                .map_or(Value::Null, |m| m.value["version"].clone());
            let body = json!({ "version": version, "previous": previous });
            let run_id = format!("release:{version}:{id}");
            let run = RunRecord::from_host(run_id, id, "release", &body, now);
            started += usize::from(journal.start_child(&run).await?);
            // After the run: a crash between the two starts it no second time, as its id is taken.
            let mark = MetadataRecord {
                namespace: RELEASES.to_owned(),
                key: format!("{id}#{version}"),
                value: json!({ "workflow": id, "version": version }),
                updated_at_ms: now,
            };
            marks.put(&mark).await?;
            for old in ran.iter().skip(KEPT - 1) {
                marks.delete(RELEASES, &old.key).await?;
            }
        }
        if started > 0 {
            crate::wake::wakeups().wake_runs();
        }
        Ok(started)
    }
}
