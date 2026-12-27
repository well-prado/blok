//! `GET /__blok/api/v1/runs/:id`: one run as the engine did it, on the workflow it ran.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use blok_domain::BlokError;
use blok_domain::error::CODE_TRY_STOPPED;
use blok_engine::{
    RunJournal, RunPlan, RunRecord, RunSearch, RunState, RunStatus, RunValues, SEALED_VALUE,
    TOO_LARGE_VALUE, TraceQuery, TraceRun, TraceSpan, is_try, redact_run_input, run_error,
};
use serde_json::{Value, json};

use super::steps::{Facts, StepView, of_values, view};
use crate::studio_api::StudioState;

type Answer = (StatusCode, Json<Value>);

pub(super) async fn get_run(State(state): State<StudioState>, Path(id): Path<String>) -> Answer {
    match read(&state, &id).await {
        Ok(Some(mut answer)) => {
            // A run answers without it when its usage cannot be read.
            answer["ai"] = super::ai::of_run(&state, &id).await.unwrap_or_default();
            (StatusCode::OK, Json(answer))
        }
        Ok(None) => none_kept(&id),
        Err(err) => {
            let body = json!({ "error": err.code, "message": err.message });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body))
        }
    }
}

pub(super) fn none_kept(id: &str) -> Answer {
    let message = format!("No run \"{id}\" is kept.");
    let body = json!({ "error": "run_not_found", "message": message });
    (StatusCode::NOT_FOUND, Json(body))
}

/// The run as the API answers it, without its secrets; `None` when none is kept.
pub(super) async fn read(state: &StudioState, id: &str) -> Result<Option<Value>, BlokError> {
    let mut answer = kept_run(state, id).await?;
    if let Some(answer) = &mut answer {
        add_facts(state, id, answer).await?;
        state.engine.redactor().redact(answer);
    }
    Ok(answer)
}

/// Its number, who started it and what it is about, as the list of runs has them.
async fn add_facts(state: &StudioState, id: &str, answer: &mut Value) -> Result<(), BlokError> {
    let Some(store) = &state.trace_store else {
        return Ok(());
    };
    let search = RunSearch {
        run_ids: vec![id.to_owned()],
        limit: 1,
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let found = match store.search_runs(&search).await {
        Ok(found) => found.runs.into_iter().next(),
        Err(err) if err.code == "run_search_unsupported" => None,
        Err(err) => return Err(err),
    };
    if let Some(run) = found {
        answer["run"]["number"] = json!(run.number);
        answer["run"]["startedBy"] = json!(run.facts.started_by);
        answer["run"]["subject"] = json!(run.facts.subject);
        answer["run"]["tags"] = json!(run.facts.tags);
    }
    Ok(())
}

async fn kept_run(state: &StudioState, id: &str) -> Result<Option<Value>, BlokError> {
    let (trace, spans) = history(state, id).await?;
    if let Some(journal) = &state.journal
        && let Some(run) = journal.get_run(id).await?
    {
        return durable(state, journal.as_ref(), run, trace.as_ref(), &spans)
            .await
            .map(Some);
    }
    Ok(trace.map(|run| {
        let plan = state.engine.plan(&run.workflow_id);
        plain(state, &run, &spans, plan.map(Arc::as_ref))
    }))
}

pub(super) async fn history(
    state: &StudioState,
    id: &str,
) -> Result<(Option<TraceRun>, Vec<TraceSpan>), BlokError> {
    let Some(store) = &state.trace_store else {
        return Ok((None, Vec::new()));
    };
    let query = TraceQuery {
        run_id: Some(id.to_owned()),
        limit: 1,
        ..TraceQuery::default()
    };
    let run = store.query_runs(&query).await?.into_iter().next();
    Ok((run, store.get_spans(id).await?))
}

async fn durable(
    state: &StudioState,
    journal: &dyn RunJournal,
    run: RunRecord,
    trace: Option<&TraceRun>,
    spans: &[TraceSpan],
) -> Result<Value, BlokError> {
    let events = journal.list_events(&run.run_id).await?;
    let RunValues { steps, .. } = journal.stored_values(&run.run_id).await?;
    let signals = journal.taken_signals(&run.run_id).await?;
    let (plan, from) = plan_of(state, journal, &run).await?;
    let now = state.clock.now_ms();
    let open = !run.status.has_ended();
    let waiting_at = run
        .wakeup_step_key
        .as_deref()
        .filter(|_| run.status == RunStatus::Waiting);
    let facts = Facts {
        run_id: &run.run_id,
        root: &run.workflow_id,
        plan: plan.as_deref(),
        outputs: Some(&steps),
        events: &events,
        spans,
        waiting_at,
        open,
        error: run.error.as_deref(),
        signals: &signals,
        now_ms: now,
    };
    let (steps, more) = view(&facts);
    // Let go after a passing error, for the next worker to try it again.
    let released = run.lease.lease_until_ms.is_none() && run.error.is_some();
    let retrying = run.status == RunStatus::Running && released;
    let retry_at = run.lease.next_at_ms.filter(|_| retrying);
    Ok(json!({
        "run": {
            "id": run.run_id,
            "workflow": run.workflow_id,
            "status": if retrying { "retrying" } else { run.status.as_str() },
            "durable": true,
            "startedAtMs": run.created_at_ms,
            "endedAtMs": (!open).then_some(run.updated_at_ms),
            // The time it took, waits included; an open run has none yet.
            "durationMs": (!open).then(|| run.updated_at_ms.saturating_sub(run.created_at_ms)),
            "error": run.error,
            // The error's own words, without the code and the node before them.
            "message": run.error.as_deref().map(|error| run_error(Some(error))["message"].take()),
            "attempt": run.lease.attempt,
            "retryAtMs": retry_at,
            "waitingUntilMs": run.wakeup_at_ms.filter(|_| waiting_at.is_some()),
            "key": run.run_key,
            "parentRunId": run.parent_run_id,
            "abandoned": run.abandoned,
            "cancel": run.cancel,
            "retryOf": run.retry_of,
            "traceId": trace.and_then(|t| t.trace_id.clone()),
            "input": kept(Some(redact_run_input(&run.input))),
            "output": kept(run.output),
        },
        "workflowFrom": from,
        // Whether a new run would take the same workflow, and all it calls.
        "workflowIsCurrent": plan.as_deref().map(RunPlan::hash) == state.engine.plan_hash(&run.workflow_id),
        "workflow": plan.as_deref().and_then(|plan| plan.definition(&run.workflow_id)),
        "steps": steps,
        "moreSteps": more,
    }))
}

/// The steps of a run laid on `plan`, which need not be the one it ran; `None` when it is not kept.
pub(super) async fn steps_on(
    state: &StudioState,
    id: &str,
    plan: &RunPlan,
) -> Result<Option<Vec<StepView>>, BlokError> {
    let (trace, spans) = history(state, id).await?;
    let mut facts = Facts {
        run_id: id,
        root: plan.root(),
        plan: Some(plan),
        outputs: None,
        events: &[],
        spans: &spans,
        waiting_at: None,
        open: false,
        error: None,
        signals: &[],
        now_ms: state.clock.now_ms(),
    };
    if let Some(journal) = &state.journal
        && let Some(run) = journal.get_run(id).await?
    {
        let events = journal.list_events(id).await?;
        let RunValues { steps, .. } = journal.stored_values(id).await?;
        let signals = journal.taken_signals(id).await?;
        facts.outputs = Some(&steps);
        facts.events = &events;
        facts.signals = &signals;
        facts.open = !run.status.has_ended();
        return Ok(Some(view(&facts).0));
    }
    Ok(trace.map(|_| view(&facts).0))
}

/// The plan a run executes: the one it started with, or the one loaded now.
async fn plan_of(
    state: &StudioState,
    journal: &dyn RunJournal,
    run: &RunRecord,
) -> Result<(Option<Arc<RunPlan>>, &'static str), BlokError> {
    if let Some(hash) = &run.plan_hash
        && let Some(json) = journal.get_plan(hash).await?
        // A plan of another BLOK this one cannot read is the same as none.
        && let Ok(plan) = RunPlan::from_stored(hash, &json)
    {
        return Ok((Some(Arc::new(plan)), "run"));
    }
    Ok((state.engine.plan(&run.workflow_id).cloned(), "now"))
}

/// A run that needed no journal: the engine kept its times, and what it read and
/// answered only as `keepValues` says.
pub(super) fn plain(
    state: &StudioState,
    run: &TraceRun,
    spans: &[TraceSpan],
    plan: Option<&RunPlan>,
) -> Value {
    let facts = Facts {
        run_id: &run.run_id,
        root: &run.workflow_id,
        plan,
        outputs: None,
        events: &[],
        spans,
        waiting_at: None,
        open: false,
        error: run.error_code.as_deref(),
        signals: &[],
        now_ms: state.clock.now_ms(),
    };
    let (steps, more) = view(&facts);
    // The run's own span has no path: the engine kept its request and its answer there.
    let own = spans.iter().find(|span| span.span.path.is_none());
    let values = own.and_then(|span| span.values.as_deref());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ended_at = run.started_at_ms + run.duration_ms.max(0.0) as u64;
    json!({
        "run": {
            "id": run.run_id,
            "workflow": run.workflow_id,
            "status": match run.error_code.as_deref() {
                Some(CODE_TRY_STOPPED) => json!("stopped"),
                code => json!(RunState::of_trace(run.ok, code)),
            },
            "durable": false,
            "try": is_try(&run.run_id),
            "startedAtMs": run.started_at_ms,
            "endedAtMs": ended_at,
            "durationMs": run.duration_ms,
            "error": run.error_code.as_deref().filter(|code| *code != CODE_TRY_STOPPED),
            "traceId": run.trace_id,
            "message": values.and_then(|v| v.message.as_deref()),
            "input": of_values(values, |v| v.input.as_ref()),
            "output": of_values(values, |v| v.output.as_ref()),
        },
        "workflowFrom": "now",
        "workflowIsCurrent": Value::Null,
        "workflow": plan.and_then(|plan| plan.definition(&run.workflow_id)),
        "steps": steps,
        "moreSteps": more,
    })
}

/// A value the engine kept, or that it kept none: `null` alone could be either.
pub(super) fn kept(value: Option<Value>) -> Value {
    match value {
        Some(value) if value == SEALED_VALUE => json!({ "kept": false, "why": "sealed" }),
        Some(value) if value == TOO_LARGE_VALUE => json!({ "kept": false, "why": "too_large" }),
        Some(value) => json!({ "kept": true, "value": value }),
        None => json!({ "kept": false }),
    }
}
