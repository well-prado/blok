//! Running a run again (BLOK-417, ADR 0022 addendum): a new run with the input the ended one
//! stored, on the workflow loaded now, or on the version the first one ran.
//!
//! An ended run's input lost its secrets (ADR 0030): what the workflow would read as a
//! placeholder is `missing`, and the new run does not start until the caller fills it in.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use blok_domain::never_store::is_never_stored;
use blok_domain::{BlokError, ErrorCategory};

use super::Engine;
use crate::nodes::signal::fresh_dedupe_key;
use crate::ports::{
    CODE_RUN_NOT_FOUND, RetryOf, RunEventKind, RunJournal, RunLease, RunRecord, RunStatus,
};
use crate::redact::{REDACTED, blank_headers};
use crate::run_search::{BATCH_TAG, RunFacts};

/// The run stored no input, or one whose secrets are gone and were not given again.
pub const CODE_INPUT_NOT_KEPT: &str = "input_not_kept";
const NODE: &str = "engine";

/// How to run a run again.
#[derive(Debug, Clone, Default)]
pub struct RerunAsk {
    /// The caller's `Idempotency-Key`: the same key makes one new run, however often it asks.
    pub key: Option<String>,
    pub by: Option<String>,
    /// On the workflow version the first run had, instead of the one loaded now.
    pub original_version: bool,
    /// Values for `missing` places, by JSON pointer (`/body/password`).
    pub fill: Map<String, Value>,
    /// The request that runs many again, which the new run is found by (`BATCH_TAG`).
    pub batch: Option<String>,
}

/// What running a run again means, before it is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerunPlan {
    /// JSON pointers into the input whose values the run no longer has.
    pub missing: Vec<String>,
    /// The steps with effects the first run started, which happen again.
    pub repeats: Vec<String>,
}

/// The new run. `record` is held by this engine when it was asked to run it (`run_claimed`).
#[derive(Debug, Clone)]
pub struct Rerun {
    pub record: RunRecord,
    /// False when an earlier request with the same key made it.
    pub created: bool,
    pub repeats: Vec<String>,
}

/// The error of what would run on the request of a run whose workflow has `neverStore`.
pub(super) fn input_not_kept(run_id: &str) -> BlokError {
    let message = format!(
        "Run \"{run_id}\" stored no request (\"neverStore\", ADR 0083), so it cannot go on or run again. Send the request again."
    );
    conflict(CODE_INPUT_NOT_KEPT, message)
}

impl Engine {
    /// What [`Engine::rerun`] would need and repeat; starts nothing.
    pub async fn plan_rerun(&self, run_id: &str, ask: &RerunAsk) -> Result<RerunPlan, BlokError> {
        let run = self.ended_run(run_id).await?;
        let workflow = self.workflow_text(&run, ask.original_version).await?;
        let (_, missing) = self.input_again(&run, ask, &workflow)?;
        let repeats = self.started_steps(run_id).await?;
        Ok(RerunPlan { missing, repeats })
    }

    /// Creates a run with the input of one that ended, linked to it (`retryOf`). With `hold` this
    /// engine holds it and the caller runs it ([`Engine::run_claimed`]); without, a worker takes it.
    pub async fn rerun(
        &self,
        run_id: &str,
        ask: &RerunAsk,
        hold: bool,
    ) -> Result<Rerun, BlokError> {
        let run = self.ended_run(run_id).await?;
        let journal = self.journal.as_ref().ok_or_else(|| not_found(run_id))?;
        let repeats = self.started_steps(run_id).await?;
        let new_id = new_run_id(run_id, ask.key.as_deref());
        if let Some(record) = journal.get_run(&new_id).await? {
            let created = false;
            return Ok(Rerun {
                record,
                created,
                repeats,
            });
        }
        let workflow = self.workflow_text(&run, ask.original_version).await?;
        let (input, missing) = self.input_again(&run, ask, &workflow)?;
        if !missing.is_empty() {
            return Err(input_gone(run_id, &missing));
        }
        let now = self.clock.now_ms();
        let record = RunRecord {
            run_id: new_id,
            plan_hash: run.plan_hash.clone().filter(|_| ask.original_version),
            status: RunStatus::Running,
            input,
            output: None,
            error: None,
            wakeup_step_key: None,
            wakeup_at_ms: None,
            // A business key (`run/start@1`) still names one open run; a request's
            // `Idempotency-Key` belongs to the first run's answer.
            run_key: run.run_key.clone().filter(|_| run.holds_business_key()),
            parent_run_id: None,
            retry_of: Some(RetryOf {
                run_id: run_id.to_owned(),
                by: ask.by.clone(),
            }),
            abandoned: None,
            cancel: None,
            waited_ms: 0,
            created_at_ms: now,
            updated_at_ms: now,
            facts: again(&run.facts, ask),
            lease: if hold {
                self.new_lease(now, true)
            } else {
                RunLease {
                    next_at_ms: Some(now),
                    ..RunLease::default()
                }
            },
            ..run
        };
        let created = journal.start_child(&record).await?;
        if !hold {
            crate::wake::wakeups().wake_runs();
        }
        Ok(Rerun {
            record,
            created,
            repeats,
        })
    }

    async fn ended_run(&self, run_id: &str) -> Result<RunRecord, BlokError> {
        let run = match &self.journal {
            Some(journal) => journal.get_run(run_id).await?,
            None => None,
        };
        let run = run.ok_or_else(|| not_found(run_id))?;
        if run.status.has_ended() {
            return Ok(run);
        }
        let status = run.status.as_str();
        Err(conflict(
            "run_not_finished",
            format!("Run \"{run_id}\" is {status}: it runs again once it ended. Cancel it first."),
        ))
    }

    /// The stored input with `ask.fill` in it, and the places still missing. A credential header
    /// or cookie the workflow does not read is left out: nothing would miss it.
    fn input_again(
        &self,
        run: &RunRecord,
        ask: &RerunAsk,
        workflow: &str,
    ) -> Result<(Value, Vec<String>), BlokError> {
        if is_never_stored(&run.input) {
            return Err(input_not_kept(&run.run_id));
        }
        let mut input = run.input.clone();
        for part in ["headers", "cookies"] {
            let reads = format!("request.{part}");
            let whole = [format!("{reads}}}"), format!("{reads} ")];
            let all = whole.iter().any(|text| workflow.contains(text.as_str()));
            if let Some(Value::Object(values)) = input.get_mut(part) {
                values.retain(|name, value| {
                    let read = all
                        || (workflow.contains(&reads)
                            && workflow.contains(&name.to_ascii_lowercase()));
                    read || value != REDACTED
                });
            }
        }
        let mut places = Vec::new();
        find_hidden(&input, &mut String::new(), &mut places);
        for (place, value) in &ask.fill {
            let slot = places.iter().position(|known| known == place);
            let (Some(at), Some(target)) = (slot, input.pointer_mut(place)) else {
                let message = format!("\"{place}\" is not a value this run lost.");
                return Err(BlokError::invalid_input(message, NODE).with_http_status(400));
            };
            if self.never_stored(place) {
                let message = format!(
                    "\"{place}\" is a header no run may store (blok.json \"neverStore\"): send the request again."
                );
                return Err(BlokError::invalid_input(message, NODE).with_http_status(400));
            }
            *target = value.clone();
            places.swap_remove(at);
        }
        places.sort_unstable();
        Ok((input, places))
    }

    /// A request a run had, for a file other people read: nothing the project hides, and of the
    /// headers and cookies only those the workflow reads by name.
    pub fn input_to_share(&self, workflow: &str, input: &Value) -> Value {
        let hidden = self.redactor.finished_input(input);
        let mut input = hidden.unwrap_or_else(|| input.clone());
        blank_headers(&mut input, &self.never_store);
        let text = self.plans.get(workflow).map(|plan| plan.json());
        let text = text.unwrap_or_default().to_ascii_lowercase();
        for part in ["headers", "cookies"] {
            let Some(Value::Object(values)) = input.get_mut(part) else {
                continue;
            };
            values.retain(|name, _| {
                let name = name.to_ascii_lowercase();
                [".", "['", "[\\\""].iter().any(|opens| {
                    let reads = format!("request.{part}{opens}{name}");
                    let mut found = text.match_indices(&reads);
                    // `x-id` is not read by `x-id-2`.
                    found.any(|(at, _)| {
                        let next = text[at + reads.len()..].chars().next();
                        !next.is_some_and(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
                    })
                })
            });
        }
        input
    }

    fn never_stored(&self, place: &str) -> bool {
        let listed = |name: &str| {
            self.never_store
                .iter()
                .any(|kept_out| kept_out.eq_ignore_ascii_case(name))
        };
        match place.strip_prefix("/headers/") {
            Some(header) => listed(header),
            None => place.starts_with("/cookies/") && listed("cookie"),
        }
    }

    /// The workflow the new run follows, as lowercase text.
    async fn workflow_text(&self, run: &RunRecord, original: bool) -> Result<String, BlokError> {
        let id = &run.workflow_id;
        let plan = match (&run.plan_hash, original) {
            (Some(hash), true) => Some(self.load_plan(hash).await?),
            (None, true) => {
                let message = format!("The version of {id} this run had was not kept.");
                return Err(conflict("run_plan_missing", message));
            }
            (_, false) => self.plans.get(id).cloned(),
        };
        let gone = || {
            let message = format!("The app no longer has the workflow {id}.");
            conflict("workflow_not_found", message)
        };
        Ok(plan.ok_or_else(gone)?.json().to_ascii_lowercase())
    }

    async fn started_steps(&self, run_id: &str) -> Result<Vec<String>, BlokError> {
        let Some(journal) = &self.journal else {
            return Ok(Vec::new());
        };
        let mut steps: Vec<String> = Vec::new();
        for event in journal.list_events(run_id).await? {
            let undo = event.step_key.split(':').any(|part| part == "undo");
            if event.kind == RunEventKind::Started && !undo && !steps.contains(&event.step_key) {
                steps.push(event.step_key);
            }
        }
        Ok(steps)
    }
}

/// The new run is about the same, and was started by who asked.
fn again(first: &RunFacts, ask: &RerunAsk) -> RunFacts {
    let mut tags = first.tags.clone();
    tags.remove(BATCH_TAG);
    tags.extend(
        ask.batch
            .iter()
            .map(|id| (BATCH_TAG.to_owned(), id.clone())),
    );
    RunFacts {
        started_by: Some("rerun".to_owned()),
        subject: ask.by.clone(),
        tags,
        ..RunFacts::default()
    }
}

fn new_run_id(run_id: &str, key: Option<&str>) -> String {
    let fresh = fresh_dedupe_key;
    let key = key.map_or_else(fresh, |key| format!("key {key}"));
    let digest = Sha256::digest(json!([run_id, key]).to_string());
    let hex = digest.iter().take(16).map(|byte| format!("{byte:02x}"));
    format!("run_{}", hex.collect::<String>())
}

/// The JSON pointers at which `value` reads [`REDACTED`].
pub fn placeholders(value: &Value) -> Vec<String> {
    let mut found = Vec::new();
    find_hidden(value, &mut String::new(), &mut found);
    found
}

fn find_hidden(value: &Value, at: &mut String, found: &mut Vec<String>) {
    let mut inside = |name: &str, inner: &Value| {
        let len = at.len();
        at.push('/');
        at.push_str(&name.replace('~', "~0").replace('/', "~1"));
        find_hidden(inner, at, found);
        at.truncate(len);
    };
    match value {
        Value::Object(map) => map.iter().for_each(|(name, inner)| inside(name, inner)),
        Value::Array(items) => {
            (items.iter().enumerate()).for_each(|(index, inner)| inside(&index.to_string(), inner));
        }
        Value::String(text) if text == REDACTED => found.push(at.clone()),
        _ => {}
    }
}

fn conflict(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, NODE, ErrorCategory::Conflict).with_http_status(409)
}

fn input_gone(run_id: &str, missing: &[String]) -> BlokError {
    let places = missing.join(", ");
    conflict(
        CODE_INPUT_NOT_KEPT,
        format!(
            "Run \"{run_id}\" no longer has {places}: a run that ended keeps no secrets (ADR 0030). Give them again in \"fill\"."
        ),
    )
    .with_details(json!({ "missing": missing }))
}

fn not_found(run_id: &str) -> BlokError {
    let message = format!("No run \"{run_id}\" is in the journal.");
    BlokError::new(CODE_RUN_NOT_FOUND, message, NODE, ErrorCategory::NotFound).with_http_status(404)
}
