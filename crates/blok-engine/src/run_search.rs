//! Finding runs (BLOK-423): by state, time, duration, who started them and what they are about,
//! over the runs with a journal and the ones only the trace history has.
//!
//! What a run is about are its tags: the workflow's `"tags"`, read from the request when the run
//! starts, or from a step once it ended. The journal says the state of a run it has; the trace alone cannot, since it records a
//! run that waits as an execution that ended (BLOK-422).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use blok_domain::error::{CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED};
use blok_domain::run_tags::steps_read;
use blok_domain::{Lookup, Problem, Scope, Workflow, parse_template, render_string};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Redactor;
use crate::ports::{RetryOf, RunRecord, RunStatus, TraceRun, TraceSpan};

/// The most characters of a tag's value; a longer one is cut, and so is one searched for.
pub const TAG_VALUE_MAX: usize = 200;
/// The tag that names the request that started a run with many others. A workflow's own tag names
/// have no `@`.
pub const BATCH_TAG: &str = "@batch";
/// Most steps a run's path shows.
pub const PATH_MAX: usize = 40;

/// Who started a run and what it is about, known when it starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunFacts {
    /// `http`, `cron`, `queue`, `stream`, `channel`, `mcp`, `run`, `runs` (another run failed),
    /// `release`, `rerun` or `cli`; none for a call of the engine itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// The person: the subject of the caller, or who asked to run it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    /// A cron or a channel started it and it changed nothing, so its history is kept once a minute.
    #[serde(skip)]
    pub idle: bool,
    /// Its workflow is `continuous` (ADR 0083): the passes that change nothing, and the ones that
    /// fail alike, are kept once a minute whatever the history's budget says.
    #[serde(skip)]
    pub continuous: bool,
}

/// The tags a run of `workflow` starts with. One whose template reads nothing, a list or an object is left
/// out, and so is one the project hides ([`hidden_tag`]).
pub(crate) fn tags_of(
    workflow: &Workflow,
    scope: &Scope,
    hides: &dyn Fn(&str) -> bool,
    id: &str,
) -> BTreeMap<String, String> {
    let at_start = |(name, template): &(&String, &String)| {
        steps_read(template).is_empty() && !hidden_tag(name, template, hides)
    };
    (workflow.tags.iter().filter(at_start))
        .filter_map(|(name, template)| Some((name.clone(), tag_read(template, scope, id)?)))
        .collect()
}

/// A template's value as a tag; none when it reads nothing, a list or an object.
fn tag_read(template: &str, scope: &Scope, id: &str) -> Option<String> {
    let text = match render_string(template, scope, id) {
        Ok(Lookup::Present(Value::String(text))) => text,
        Ok(Lookup::Present(value @ (Value::Number(_) | Value::Bool(_)))) => value.to_string(),
        _ => return None,
    };
    Some(tag_value(&text)).filter(|text| !text.is_empty())
}

/// The tags of a run that read its steps (BLOK-476), each read once every step it names ended.
#[derive(Debug, Default)]
pub struct LateTags(Mutex<Late>);

#[derive(Debug, Default)]
struct Late {
    waiting: Vec<LateTag>,
    read: BTreeMap<String, String>,
}

#[derive(Debug)]
struct LateTag {
    name: String,
    template: String,
    steps: Vec<String>,
}

impl LateTags {
    /// The ones of `workflow`; none when all its tags are read at the start.
    pub(crate) fn of(workflow: &Workflow, hides: &dyn Fn(&str) -> bool) -> Option<Self> {
        let waiting: Vec<LateTag> = (workflow.tags.iter())
            .map(|(name, template)| LateTag {
                name: name.clone(),
                template: template.clone(),
                steps: steps_read(template),
            })
            .filter(|tag| !tag.steps.is_empty() && !hidden_tag(&tag.name, &tag.template, hides))
            .collect();
        let read = BTreeMap::new();
        (!waiting.is_empty()).then(|| Self(Mutex::new(Late { waiting, read })))
    }

    /// The ones that can be read now and could not before.
    pub(crate) fn read(&self, scope: &Scope, id: &str) -> BTreeMap<String, String> {
        let mut late = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let ended = |tag: &mut LateTag| tag.steps.iter().all(|s| scope.get_root(s).is_some());
        let now: BTreeMap<String, String> = (late.waiting.extract_if(.., ended))
            .filter_map(|tag| Some((tag.name, tag_read(&tag.template, scope, id)?)))
            .collect();
        late.read.extend(now.clone());
        now
    }

    /// Every one read so far.
    pub(crate) fn all(&self) -> BTreeMap<String, String> {
        let late = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        late.read.clone()
    }
}

/// Whether a tag would show what the project hides: by its name, or by a name it reads.
#[must_use]
pub fn hidden_tag(name: &str, template: &str, hides: &dyn Fn(&str) -> bool) -> bool {
    let reads_hidden = || {
        parse_template(template).is_ok_and(|parts| {
            parts.iter().any(|part| match part {
                blok_domain::TemplatePart::Path(path) => path.iter().any(|name| hides(name)),
                blok_domain::TemplatePart::Literal(_) => false,
            })
        })
    };
    hides(name) || reads_hidden()
}

/// The tags of `workflow` no run will ever keep, because they show what the project hides.
#[must_use]
pub fn hidden_tags(id: &str, workflow: &Workflow, redactor: &Redactor) -> Vec<Problem> {
    let hides = |name: &str| redactor.hides(name);
    let hidden = workflow
        .tags
        .iter()
        .filter(|(name, template)| hidden_tag(name, template, &hides));
    let warned = hidden.map(|(name, _)| {
        let line = format!(
            "{id} never keeps its tag \"{name}\": it shows a name that is redacted, and tags are stored in clear."
        );
        let hint = "Tag the run with something that is not a secret.";
        let mut problem = Problem::new("hidden-tag", hint, line).warning();
        problem.workflow = Some(id.to_owned());
        problem.field = Some(format!("tags.{name}"));
        problem
    });
    warned.collect()
}

/// A tag's value as it is kept, and as it is searched for.
#[must_use]
pub fn tag_value(raw: &str) -> String {
    let clean = raw.trim().replace('\0', "");
    clean.chars().take(TAG_VALUE_MAX).collect()
}

/// What a run is doing or how it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Running,
    Waiting,
    /// Let go after a passing error, for another try.
    Retrying,
    Queued,
    Unwinding,
    Stuck,
    Completed,
    Failed,
    Compensated,
    Cancelled,
    Abandoned,
}

impl RunState {
    pub const ALL: [Self; 11] = [
        Self::Running,
        Self::Waiting,
        Self::Retrying,
        Self::Queued,
        Self::Unwinding,
        Self::Stuck,
        Self::Completed,
        Self::Failed,
        Self::Compensated,
        Self::Cancelled,
        Self::Abandoned,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retrying => "retrying",
            Self::Running => RunStatus::Running.as_str(),
            Self::Waiting => RunStatus::Waiting.as_str(),
            Self::Queued => RunStatus::Queued.as_str(),
            Self::Unwinding => RunStatus::Unwinding.as_str(),
            Self::Stuck => RunStatus::Stuck.as_str(),
            Self::Completed => RunStatus::Completed.as_str(),
            Self::Failed => RunStatus::Failed.as_str(),
            Self::Compensated => RunStatus::Compensated.as_str(),
            Self::Cancelled => RunStatus::Cancelled.as_str(),
            Self::Abandoned => RunStatus::Abandoned.as_str(),
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == raw)
    }

    /// The state of a run with a journal. `held`: some process has its lease.
    #[must_use]
    pub const fn of(status: RunStatus, held: bool, has_error: bool) -> Self {
        match status {
            RunStatus::Running if !held && has_error => Self::Retrying,
            RunStatus::Running => Self::Running,
            RunStatus::Waiting => Self::Waiting,
            RunStatus::Queued => Self::Queued,
            RunStatus::Unwinding => Self::Unwinding,
            RunStatus::Stuck => Self::Stuck,
            RunStatus::Completed => Self::Completed,
            RunStatus::Failed => Self::Failed,
            RunStatus::Compensated => Self::Compensated,
            RunStatus::Cancelled => Self::Cancelled,
            RunStatus::Abandoned => Self::Abandoned,
        }
    }

    /// The state of a run only the trace has.
    #[must_use]
    pub fn of_trace(ok: bool, error_code: Option<&str>) -> Self {
        match error_code {
            _ if ok => Self::Completed,
            Some(CODE_WORKFLOW_SUSPENDED) => Self::Waiting,
            Some(CODE_RUN_CANCELLED) => Self::Cancelled,
            _ => Self::Failed,
        }
    }

    /// Whether nothing is left to do, by the run or a person.
    #[must_use]
    pub const fn has_ended(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Compensated | Self::Cancelled | Self::Abandoned
        )
    }

    /// Whether the run did not do its work: not one that still may, nor one somebody stopped.
    #[must_use]
    pub const fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Compensated | Self::Stuck | Self::Abandoned
        )
    }
}

/// Where a page ended: the next one starts after it. Runs that start meanwhile come before the
/// first page, so none is repeated or skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCursor {
    pub started_at_ms: u64,
    /// Of one millisecond, the runs with a journal come first.
    pub durable: bool,
    pub run_id: String,
}

impl RunCursor {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(3, '.');
        let started_at_ms = parts.next()?.parse().ok()?;
        let durable = match parts.next()? {
            "d" => true,
            "p" => false,
            _ => return None,
        };
        let run_id = parts.next().filter(|id| !id.is_empty())?.to_owned();
        Some(Self {
            started_at_ms,
            durable,
            run_id,
        })
    }
}

impl std::fmt::Display for RunCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.durable { "d" } else { "p" };
        write!(f, "{}.{kind}.{}", self.started_at_ms, self.run_id)
    }
}

/// Which runs, newest first. Every condition given holds.
#[derive(Debug, Clone, Default)]
pub struct RunSearch {
    pub run_ids: Vec<String>,
    pub workflow_id: Option<String>,
    /// Any of these; empty: every state.
    pub states: Vec<RunState>,
    /// Started at or after, and before.
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    /// Took at least this long, waits included; an open run counts up to `now_ms`.
    pub min_ms: Option<u64>,
    pub started_by: Option<String>,
    /// Started by anything but this.
    pub not_started_by: Option<String>,
    pub subject: Option<String>,
    pub parent_run_id: Option<String>,
    pub retry_of: Option<String>,
    pub error_code: Option<String>,
    pub tags: BTreeMap<String, String>,
    /// A run's number, its id, or the value of any of its tags.
    pub text: Option<String>,
    pub after: Option<RunCursor>,
    pub limit: u32,
    pub now_ms: u64,
}

impl RunSearch {
    /// Whether it may find runs in `state`.
    #[must_use]
    pub fn takes(&self, state: RunState) -> bool {
        self.states.is_empty() || self.states.contains(&state)
    }

    /// `text` as a run's number: `4821` or `#4821`.
    #[must_use]
    pub fn number(&self) -> Option<u64> {
        let text = self.text.as_deref()?;
        text.strip_prefix('#').unwrap_or(text).parse().ok()
    }

    /// Whether it asks for something only a run with a journal has.
    #[must_use]
    pub fn only_durable(&self) -> bool {
        self.parent_run_id.is_some() || self.retry_of.is_some()
    }
}

/// One run of a list.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRow {
    pub id: String,
    pub workflow: String,
    pub status: RunState,
    /// Its place among the runs of its workflow; none until its first execution was recorded.
    pub number: Option<u64>,
    pub durable: bool,
    pub started_at_ms: u64,
    pub ended_at_ms: Option<u64>,
    /// Waits included; an open run has none yet.
    pub duration_ms: Option<f64>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub attempt: u64,
    pub retry_at_ms: Option<u64>,
    pub waiting_until_ms: Option<u64>,
    pub key: Option<String>,
    pub parent_run_id: Option<String>,
    pub retry_of: Option<RetryOf>,
    pub trace_id: Option<String>,
    #[serde(flatten)]
    pub facts: RunFacts,
    /// The wait it is at.
    #[serde(skip)]
    pub waiting_at: Option<String>,
    /// How long its last execution worked, waits not included.
    #[serde(skip)]
    pub worked_ms: Option<f64>,
}

impl RunRow {
    /// A run with a journal. What only its history knows comes with [`RunRow::see`].
    #[must_use]
    pub fn durable(run: RunRecord) -> Self {
        let held = run.lease.lease_until_ms.is_some();
        let state = RunState::of(run.status, held, run.error.is_some());
        let ended = state.has_ended();
        #[allow(clippy::cast_precision_loss)]
        let took = run.updated_at_ms.saturating_sub(run.created_at_ms) as f64;
        let waiting = state == RunState::Waiting;
        let retrying = state == RunState::Retrying;
        Self {
            error_code: run.error.as_deref().and_then(code_of),
            id: run.run_id,
            workflow: run.workflow_id,
            status: state,
            number: None,
            durable: true,
            started_at_ms: run.created_at_ms,
            ended_at_ms: ended.then_some(run.updated_at_ms),
            duration_ms: ended.then_some(took),
            error: run.error,
            attempt: run.lease.attempt,
            retry_at_ms: run.lease.next_at_ms.filter(|_| retrying),
            waiting_until_ms: run.wakeup_at_ms.filter(|_| waiting),
            key: run.run_key,
            parent_run_id: run.parent_run_id,
            retry_of: run.retry_of,
            trace_id: None,
            facts: run.facts,
            waiting_at: run.wakeup_step_key.filter(|_| waiting),
            worked_ms: None,
        }
    }

    /// A run only the history has.
    #[must_use]
    pub fn plain(run: TraceRun) -> Self {
        let state = RunState::of_trace(run.ok, run.error_code.as_deref());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ended_at = run.started_at_ms + run.duration_ms.max(0.0) as u64;
        let ended = state.has_ended();
        let error = run.error_code.filter(|_| ended);
        Self {
            id: run.run_id,
            workflow: run.workflow_id,
            status: state,
            number: None,
            durable: false,
            started_at_ms: run.started_at_ms,
            ended_at_ms: ended.then_some(ended_at),
            duration_ms: ended.then_some(run.duration_ms),
            error: error.clone(),
            error_code: error,
            attempt: 1,
            retry_at_ms: None,
            waiting_until_ms: None,
            key: None,
            parent_run_id: None,
            retry_of: None,
            trace_id: run.trace_id,
            facts: run.facts,
            waiting_at: None,
            worked_ms: Some(run.duration_ms),
        }
    }

    /// Takes what the history has of a run with a journal.
    pub fn see(&mut self, trace_id: Option<String>, worked_ms: f64) {
        self.trace_id = trace_id;
        self.worked_ms = Some(worked_ms);
    }

    #[must_use]
    pub fn cursor(&self) -> RunCursor {
        RunCursor {
            started_at_ms: self.started_at_ms,
            durable: self.durable,
            run_id: self.id.clone(),
        }
    }

    /// How long it took, or has taken until `now_ms`.
    #[must_use]
    pub fn took_ms(&self, now_ms: u64) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        self.duration_ms
            .unwrap_or_else(|| now_ms.saturating_sub(self.started_at_ms) as f64)
    }

    /// Whether `search` finds it, for a store that looks at every run. The SQL store says the same
    /// in its statements, and one conformance test holds both to it.
    #[must_use]
    pub fn matches(&self, search: &RunSearch) -> bool {
        fn is(wanted: Option<&String>, has: Option<&String>) -> bool {
            wanted.is_none_or(|wanted| has == Some(wanted))
        }
        let found = |text: &String| {
            *text == self.id
                || search.number().is_some() && search.number() == self.number
                || self
                    .facts
                    .tags
                    .values()
                    .any(|value| *value == tag_value(text))
        };
        let tagged = |(name, value): (&String, &String)| {
            self.facts.tags.get(name) == Some(&tag_value(value))
        };
        let of = self.retry_of.as_ref().map(|of| &of.run_id);
        #[allow(clippy::cast_precision_loss)]
        let long = |least: u64| self.took_ms(search.now_ms) >= least as f64;
        (search.run_ids.is_empty() || search.run_ids.contains(&self.id))
            && is(search.workflow_id.as_ref(), Some(&self.workflow))
            && (search.states.is_empty() || search.states.contains(&self.status))
            && search.since_ms.is_none_or(|at| self.started_at_ms >= at)
            && search.until_ms.is_none_or(|at| self.started_at_ms < at)
            && search.min_ms.is_none_or(long)
            && is(search.started_by.as_ref(), self.facts.started_by.as_ref())
            && (search.not_started_by.is_none() || search.not_started_by != self.facts.started_by)
            && is(search.subject.as_ref(), self.facts.subject.as_ref())
            && is(search.parent_run_id.as_ref(), self.parent_run_id.as_ref())
            && is(search.retry_of.as_ref(), of)
            && is(search.error_code.as_ref(), self.error_code.as_ref())
            && search.tags.iter().all(tagged)
            && search.text.as_ref().is_none_or(found)
    }
}

/// The code of a run's error as the journal keeps it (`[code] (node): message`).
fn code_of(error: &str) -> Option<String> {
    let (code, _) = error.strip_prefix('[')?.split_once("] (")?;
    Some(code.to_owned())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunPage {
    pub runs: Vec<RunRow>,
    /// Where the next page starts; none on the last.
    pub next: Option<RunCursor>,
}

impl RunPage {
    /// The first `limit` of `runs`, which are in order and one longer when there are more.
    #[must_use]
    pub fn of(mut runs: Vec<RunRow>, limit: u32) -> Self {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let more = runs.len() > limit;
        runs.truncate(limit);
        let next = runs.last().filter(|_| more).map(RunRow::cursor);
        Self { runs, next }
    }
}

/// Why a run was not deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptWhy {
    /// It still has something to do, by itself or by a person.
    NotEnded,
    /// The run that started it is open, and would start it a second time.
    ParentOpen,
    /// Its `Idempotency-Key` may still be sent again, and would run it a second time.
    AnswersAKey,
    /// A job among the dead letters goes on from what it did.
    DeadLetter,
    NotFound,
}

/// How long an ended run answers a request's key before it may be deleted.
const KEY_ANSWERED_MS: u64 = 86_400_000;

/// Why a run with a journal must stay, if it must. `parent_open`: the run that started it is;
/// `dead`: its queue job is among the dead letters.
#[must_use]
pub fn kept_because(
    run: &RunRecord,
    parent_open: bool,
    dead: bool,
    now_ms: u64,
) -> Option<KeptWhy> {
    let answers = run.run_key.is_some() && !run.holds_business_key();
    let recent = run.updated_at_ms.saturating_add(KEY_ANSWERED_MS) > now_ms;
    match () {
        () if !run.status.has_ended() => Some(KeptWhy::NotEnded),
        () if parent_open => Some(KeptWhy::ParentOpen),
        () if dead => Some(KeptWhy::DeadLetter),
        () if answers && recent => Some(KeptWhy::AnswersAKey),
        () => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletedRuns {
    pub deleted: Vec<String>,
    pub kept: Vec<(String, KeptWhy)>,
}

/// A step a run did, for the small drawing of its path in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathStep {
    /// The step's path; every item of an `each` is one.
    pub path: String,
    /// `succeeded`, `failed`, `running` or `waiting`.
    pub state: &'static str,
}

/// What an open run did besides its spans: the steps its journal has, and the ones that started.
#[derive(Debug, Clone, Default)]
pub struct OpenSteps {
    pub done: Vec<String>,
    pub started: Vec<String>,
}

/// The path of a run at its own level: not the steps inside the workflows it called, nor undos.
#[must_use]
pub fn path_of(row: &RunRow, spans: &[TraceSpan], open: &OpenSteps) -> Vec<PathStep> {
    let mut path: Vec<PathStep> = Vec::new();
    let mut put = |key: &str, state: &'static str, only_new: bool| {
        let name = key.split('[').next().unwrap_or(key);
        match path.iter_mut().find(|step| step.path == name) {
            Some(_) if only_new => {}
            // One item of an `each` that failed marks them all.
            Some(step) if key.contains('[') && step.state == "failed" => {}
            Some(step) => step.state = state,
            None => path.push(PathStep {
                path: name.to_owned(),
                state,
            }),
        }
    };
    for span in spans.iter().map(|saved| &saved.span) {
        let (Some(key), None) = (&span.path, &span.within) else {
            continue;
        };
        // A step read back from the journal said how it went when it ran.
        if span.attempts == 0 || key.split(':').any(|part| part == "undo") {
            continue;
        }
        let state = match span.error.as_deref() {
            None => "succeeded",
            Some(CODE_WORKFLOW_SUSPENDED) => "waiting",
            Some(_) => "failed",
        };
        put(key, state, false);
    }
    let own = |key: &&String| !key.contains(['~', ':']) && !key.starts_with("__");
    if !row.status.has_ended() {
        for key in open.done.iter().filter(own) {
            put(key, "succeeded", true);
        }
        for key in open.started.iter().filter(own) {
            put(key, "running", true);
        }
    }
    if let Some(key) = &row.waiting_at {
        put(key, "waiting", false);
    }
    path.truncate(PATH_MAX);
    path
}
