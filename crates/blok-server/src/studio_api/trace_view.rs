//! One run's whole trace for Studio (CLOUD-15): every BLOK run of the same W3C trace with its
//! steps, and the spans outside services sent over OTLP, all named by the span ids the OTLP
//! exporter writes, so each span finds its parent whichever side made it.

use blok_domain::{BlokError, UnitKind};
use blok_engine::{ExternalSpan, TraceQuery, TraceRun, TraceSpan, TraceStore};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::otlp::step_ids;
use crate::trace_context::{run_trace_id, segment_span_id};

/// Runs of one trace read, and outside spans of it.
const MAX_RUNS: u32 = 50;
const MAX_EXTERNAL: u32 = 1_000;

/// One span of the trace view.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewSpan {
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub name: String,
    /// `run` (an execution of a BLOK run), `step` (one of its steps) or `external`.
    pub kind: &'static str,
    /// Sent by an outside service, not BLOK.
    pub external: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub attributes: Map<String, Value>,
}

/// The trace `run` belongs to: its id and every span of it this host knows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceView {
    pub trace_id: String,
    pub spans: Vec<ViewSpan>,
}

/// The trace of `run`: its runs (this one first) and their steps, then the outside spans.
pub async fn trace_view(store: &dyn TraceStore, run: &TraceRun) -> Result<TraceView, BlokError> {
    let trace_id = run
        .trace_id
        .clone()
        .unwrap_or_else(|| format!("{:032x}", run_trace_id(&run.run_id)));
    let query = TraceQuery {
        trace_id: Some(trace_id.clone()),
        limit: MAX_RUNS,
        ..TraceQuery::default()
    };
    let mut runs = vec![run.clone()];
    runs.extend(
        store
            .query_runs(&query)
            .await?
            .into_iter()
            .filter(|other| other.run_id != run.run_id),
    );
    let mut spans = Vec::new();
    for member in &runs {
        spans.push(run_span(member));
        let segment = segment_span_id(&member.run_id, member.started_at_ms);
        for saved in store.get_spans(&member.run_id).await? {
            if let Some(span) = step_span(&saved, segment) {
                spans.push(span);
            }
        }
    }
    let external = store.external_spans(&trace_id, MAX_EXTERNAL).await?;
    spans.extend(external.iter().map(external_span));
    Ok(TraceView { trace_id, spans })
}

fn run_span(run: &TraceRun) -> ViewSpan {
    ViewSpan {
        span_id: format!("{:016x}", segment_span_id(&run.run_id, run.started_at_ms)),
        parent_span_id: run.parent_span_id.clone(),
        name: run.workflow_id.clone(),
        kind: "run",
        external: false,
        service: None,
        run_id: Some(run.run_id.clone()),
        #[allow(clippy::cast_precision_loss)]
        start_ms: run.started_at_ms as f64,
        duration_ms: run.duration_ms,
        ok: run.ok,
        error: run.error_code.clone(),
        attributes: Map::new(),
    }
}

/// A step of an execution; the run's own top-level workflow span is the run row itself.
fn step_span(saved: &TraceSpan, segment: u64) -> Option<ViewSpan> {
    let span = &saved.span;
    if span.kind == UnitKind::Workflow && span.parent.is_none() {
        return None;
    }
    let (span_id, parent) = step_ids(saved, Some(segment));
    let name = span
        .path
        .clone()
        .or_else(|| span.key.clone())
        .unwrap_or_else(|| span.id.clone());
    let mut attributes = Map::new();
    attributes.insert("blok.node".to_owned(), Value::String(span.id.clone()));
    #[allow(clippy::cast_precision_loss)]
    let end_ms = saved.recorded_at_ms as f64;
    Some(ViewSpan {
        span_id: format!("{span_id:016x}"),
        parent_span_id: parent.map(|p| format!("{p:016x}")),
        name,
        kind: "step",
        external: false,
        service: None,
        run_id: Some(saved.run_id.clone()),
        start_ms: end_ms - span.ms,
        duration_ms: span.ms,
        ok: span.ok,
        error: span.error.clone(),
        attributes,
    })
}

fn external_span(span: &ExternalSpan) -> ViewSpan {
    #[allow(clippy::cast_precision_loss)]
    let ms = |ns: u64| ns as f64 / 1_000_000.0;
    ViewSpan {
        span_id: span.span_id.clone(),
        parent_span_id: span.parent_span_id.clone(),
        name: span.name.clone(),
        kind: "external",
        external: true,
        service: Some(span.service.clone()),
        run_id: None,
        start_ms: ms(span.start_unix_nano),
        duration_ms: ms(span.end_unix_nano.saturating_sub(span.start_unix_nano)),
        ok: span.status_code != 2,
        error: span
            .status_message
            .clone()
            .filter(|_| span.status_code == 2),
        attributes: span.attributes.clone(),
    }
}
