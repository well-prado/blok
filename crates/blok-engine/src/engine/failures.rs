//! Telling a workflow that a run failed (`trigger.runs`, ADR 0075). A failure is noted next to
//! the run, before the run ends, so a crash cannot lose it; a worker then starts the workflows
//! that hear about it, each as a durable run of its own whose id names the failure, so it starts
//! once. Failures of one kind that come close together start one run that says how many.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::{BlokError, FailureKind};
use serde_json::{Value, json};

use super::Engine;
use crate::context::CallOptions;
use crate::deferred::DeferredJournal;
use crate::ports::{
    CODE_RUN_RETRYING, FailureEnd, NotedFailure, OverdueDeadline, RunFailure, RunJournal,
    RunRecord, RunStatus,
};
use crate::run_trace::{next_run_id, without_secrets};

/// After it told of a failure, a worker gathers the ones like it for this long.
pub const FAILURE_GAP_MS: u64 = 60_000;
/// How long a worker that took failures has to tell them before another one may.
const TAKEN_MS: u64 = 60_000;
/// When to look again at a failure whose run has not ended yet.
const OPEN_MS: u64 = 5_000;
/// How the ids of the runs that tell of a failure begin; a run they start has it in its id too.
const TOLD: &str = "told:";
/// Characters of an error's message kept.
const MESSAGE_CHARS: usize = 2_000;

/// The step whose failure ended the run: the first one whose failure was final.
#[derive(Debug, Clone, Default)]
pub struct FailedStep(Arc<Mutex<Option<String>>>);

impl FailedStep {
    pub(super) fn set(&self, step_key: String) {
        self.held().get_or_insert(step_key);
    }

    /// A `catch` took the failure: the run goes on.
    pub(super) fn clear(&self) {
        *self.held() = None;
    }

    fn get(&self) -> String {
        self.held().clone().unwrap_or_default()
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Engine {
    /// The workflows that hear that `kind` happened to a run of `workflow`. None for one that
    /// itself hears of failures: an alert that fails starts no other, without end.
    fn hearing(&self, kind: FailureKind, workflow: &str) -> Vec<&String> {
        let trigger = |id: &String| self.workflow(id)?.trigger.as_ref()?.runs.as_ref();
        if trigger(&workflow.to_owned()).is_some() {
            return Vec::new();
        }
        let hears = |id: &&String| trigger(id).is_some_and(|runs| runs.hears(kind, workflow));
        self.plans.keys().filter(hears).collect()
    }

    /// Notes that a journaled run is about to end in `status`. A failure to note it is logged:
    /// the run's own end matters more.
    pub(super) async fn note_end(
        &self,
        journal: &DeferredJournal,
        run_id: &str,
        (status, err): (RunStatus, Option<&BlokError>),
        options: &CallOptions,
    ) {
        let kind = match status {
            RunStatus::Failed | RunStatus::Compensated => FailureKind::Failed,
            RunStatus::Stuck => FailureKind::Stuck,
            _ => return,
        };
        let Some(err) = err else { return };
        // A stream that tries without end says once that it is stuck (`note_stuck`), not each time.
        let endless = options.caller_retries == Some(u32::MAX);
        if kind == FailureKind::Failed && endless {
            return;
        }
        let noted = async {
            let Some(run) = journal.get_run(run_id).await? else {
                return Ok(());
            };
            if kind == FailureKind::Failed && self.answered(&run.workflow_id, options, err) {
                return Ok(());
            }
            let failure = self.failure((run_id, &run.workflow_id), kind, err);
            let failure = RunFailure {
                step: step_of(options),
                attempt: run.lease.attempt,
                started_at_ms: run.created_at_ms,
                ..failure
            };
            self.note(journal, &failure).await
        };
        self.log_unnoted(run_id, noted.await);
    }

    /// The log line of a run that failed in the background, where no caller hears of it: one
    /// `run/start@1` started, or one that went on after a wait, a retry or a crash (BLOK-647).
    pub(super) fn log_background(
        &self,
        (run_id, workflow): (&str, &str),
        failed: &FailedStep,
        err: &BlokError,
    ) {
        if err.stops_run() || err.cancels_run() || err.code == CODE_RUN_RETRYING {
            return;
        }
        let step = Some(failed.get()).filter(|step| !step.is_empty());
        let at = step.map_or_else(
            || err.node.clone(),
            |step| format!("step \"{step}\" ({})", err.node),
        );
        let message = without_secrets(&self.redactor.message(&err.message));
        self.log.error(&format!(
            "{workflow} failed with \"{}\" at {at}: {message} (run {run_id}, in the background)",
            err.code
        ));
    }

    /// Notes the failure of a run that kept no journal.
    pub(super) async fn note_plain(&self, workflow: &str, options: &CallOptions, err: &BlokError) {
        let unfinished = err.stops_run() || err.cancels_run() || err.code == CODE_RUN_RETRYING;
        let (Some(journal), None) = (&self.journal, &options.parent) else {
            return;
        };
        if unfinished || options.trial.is_some() || self.answered(workflow, options, err) {
            return;
        }
        let now = self.clock.now_ms();
        let run_id = options.run_id.clone().unwrap_or_else(|| next_run_id(now));
        let failure = RunFailure {
            step: step_of(options),
            ..self.failure((&run_id, workflow), FailureKind::Failed, err)
        };
        let noted = self.note(journal, &failure).await;
        self.log_unnoted(&run_id, noted);
    }

    /// Notes a run that waits for a person though the journal still has it open, as only the queue
    /// or stream that tries it again knows: it kills its process each time, or it fails without
    /// end and holds the ones after it.
    pub async fn note_stuck(&self, run_id: &str, workflow: &str, err: &BlokError, tries: u32) {
        let Some(journal) = &self.journal else { return };
        let failure = RunFailure {
            attempt: u64::from(tries),
            ..self.failure((run_id, workflow), FailureKind::Stuck, err)
        };
        let noted = self.note(journal, &failure).await;
        self.log_unnoted(run_id, noted);
    }

    pub(super) async fn note_late(
        &self,
        journal: &DeferredJournal,
        run: &RunRecord,
        late: &OverdueDeadline,
    ) -> Result<(), BlokError> {
        let failure = RunFailure {
            run_id: run.run_id.clone(),
            kind: FailureKind::DeadlineMissed,
            workflow_id: run.workflow_id.clone(),
            step: late.step_key.clone(),
            node: String::new(),
            code: FailureKind::DeadlineMissed.as_str().to_owned(),
            message: format!("Step \"{}\" was not done by its deadline.", late.step_key),
            attempt: run.lease.attempt,
            started_at_ms: run.created_at_ms,
            at_ms: self.clock.now_ms(),
        };
        self.note(journal, &failure).await
    }

    /// Whether the caller heard the error as an answer to what it asked (a 404, a refused body),
    /// so nothing broke. One that got a 202 hears no more of the run. The status is the one the
    /// route gives the code (BLOK-487), else the error's own.
    fn answered(&self, workflow: &str, options: &CallOptions, err: &BlokError) -> bool {
        if !options.caller_waits && !options.hears_error {
            return false;
        }
        let route = self.workflow(workflow);
        let route = route.and_then(|wf| wf.trigger.as_ref()?.http.as_ref());
        let status = route
            .and_then(|http| http.errors.get(&err.code).copied())
            .or(err.http_status)
            .unwrap_or_else(|| err.category.default_http_status());
        status < 500
    }

    fn failure(
        &self,
        (run_id, workflow): (&str, &str),
        kind: FailureKind,
        err: &BlokError,
    ) -> RunFailure {
        let now = self.clock.now_ms();
        let message = without_secrets(&self.redactor.message(&err.message));
        RunFailure {
            run_id: run_id.to_owned(),
            kind,
            workflow_id: workflow.to_owned(),
            step: String::new(),
            node: err.node.clone(),
            code: err.code.clone(),
            message: message.chars().take(MESSAGE_CHARS).collect(),
            attempt: 1,
            started_at_ms: now,
            at_ms: now,
        }
    }

    async fn note(&self, journal: &DeferredJournal, failure: &RunFailure) -> Result<(), BlokError> {
        let of_a_teller = failure.run_id.contains(TOLD);
        if of_a_teller || self.hearing(failure.kind, &failure.workflow_id).is_empty() {
            return Ok(());
        }
        journal.note_failure(failure).await
    }

    fn log_unnoted(&self, run_id: &str, noted: Result<(), BlokError>) {
        if let Err(err) = noted {
            self.log.error(&format!(
                "Run \"{run_id}\" failed, and its \"runs\" workflows will not hear of it: {err}"
            ));
        }
    }

    /// Starts the workflows that hear about the failures noted so far; returns how many runs it
    /// started. Workers call it as they poll.
    pub async fn tell_failures(&self, limit: u32) -> Result<usize, BlokError> {
        let hears = |id: &String| {
            let trigger = self.workflow(id).and_then(|wf| wf.trigger.as_ref());
            trigger.is_some_and(|trigger| trigger.runs.is_some())
        };
        let Some(journal) = self
            .journal
            .as_ref()
            .filter(|_| self.plans.keys().any(hears))
        else {
            return Ok(0);
        };
        let now = self.clock.now_ms();
        let taken = journal
            .take_failures(now, now.saturating_add(TAKEN_MS), limit)
            .await?;
        let mut alike: BTreeMap<_, Vec<NotedFailure>> = BTreeMap::new();
        for noted in taken {
            alike.entry(noted.failure.group()).or_default().push(noted);
        }
        let mut started = 0;
        for group in alike.into_values() {
            started += self.tell_group(journal, group, now).await?;
        }
        if started > 0 {
            crate::wake::wakeups().wake_runs();
        }
        Ok(started)
    }

    /// Tells of failures alike, oldest first, or puts them off.
    async fn tell_group(
        &self,
        journal: &DeferredJournal,
        group: Vec<NotedFailure>,
        now: u64,
    ) -> Result<usize, BlokError> {
        let quiet_until = (group.iter().filter_map(|noted| noted.last_told_ms).max())
            .map_or(0, |told| told.saturating_add(FAILURE_GAP_MS));
        let mut ready = Vec::new();
        for noted in group {
            let key = [noted.failure.key()];
            // It was noted before its run ended: the process may have died between the two.
            let status = (noted.run_status).filter(|_| noted.failure.kind == FailureKind::Failed);
            match status {
                Some(RunStatus::Completed | RunStatus::Cancelled) => {
                    journal.settle_failures(&key, FailureEnd::Dropped).await?;
                }
                Some(status) if status.is_open() => {
                    let later = FailureEnd::Later(now.saturating_add(OPEN_MS));
                    journal.settle_failures(&key, later).await?;
                }
                _ => ready.push(noted.failure),
            }
        }
        let keys: Vec<_> = ready.iter().map(RunFailure::key).collect();
        let Some(first) = ready.first() else {
            return Ok(0);
        };
        if quiet_until > now {
            journal
                .settle_failures(&keys, FailureEnd::Later(quiet_until))
                .await?;
            return Ok(0);
        }
        let mut started = 0;
        for id in self.hearing(first.kind, &first.workflow_id) {
            if self.is_paused(id).await {
                continue;
            }
            let run = telling(id, first, ready.len(), now);
            started += usize::from(journal.start_child(&run).await?);
        }
        journal
            .settle_failures(&keys, FailureEnd::Told(now))
            .await?;
        Ok(started)
    }
}

fn step_of(options: &CallOptions) -> String {
    let step = options.failed_step.as_ref();
    step.map(FailedStep::get).unwrap_or_default()
}

/// The run of the workflow `id` that tells of `failure`, and of `count` like it.
fn telling(id: &str, failure: &RunFailure, count: usize, now: u64) -> RunRecord {
    let body = json!({
        "runId": failure.run_id,
        "workflow": failure.workflow_id,
        "kind": failure.kind.as_str(),
        "step": failure.step,
        "error": { "code": failure.code, "message": failure.message, "node": failure.node },
        "startedAt": iso(failure.started_at_ms),
        "at": iso(failure.at_ms),
        "attempt": failure.attempt,
        "count": count,
    });
    let of = (&failure.run_id, failure.kind.as_str(), failure.at_ms);
    let run_id = format!("{TOLD}{}:{}:{}:{id}", of.0, of.1, of.2);
    RunRecord::from_host(run_id, id, "runs", &body, now)
}

fn iso(ms: u64) -> Value {
    let at = i64::try_from(ms).ok();
    let at = at.and_then(chrono::DateTime::from_timestamp_millis);
    json!(at.map(|at| crate::stdlib::iso(&at, chrono_tz::Tz::UTC)))
}
