//! Opt-in Prometheus / `OpenMetrics` exposition (`GET /metrics`) powered by `blok_engine::SpanSink`.
//!
//! Zero overhead when disabled: `blok-server` only mounts `/metrics` when a project explicitly
//! enables the `metrics` observability module (`blokctl obs add metrics`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use blok_domain::{Span, UnitKind};
use blok_engine::SpanSink;

const LATENCY_BUCKETS_MS: [f64; 10] = [
    1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1_000.0, 5_000.0,
];

#[derive(Debug, Default)]
struct DurationHistogram {
    buckets: [u64; 10],
    sum_ms: f64,
    count: u64,
}

impl DurationHistogram {
    fn observe(&mut self, ms: f64) {
        self.sum_ms += ms;
        self.count += 1;
        for (idx, bound) in LATENCY_BUCKETS_MS.iter().enumerate() {
            if ms <= *bound {
                self.buckets[idx] += 1;
            }
        }
    }
}

#[derive(Debug, Default)]
struct MetricsState {
    workflow_runs: BTreeMap<(String, &'static str), u64>,
    workflow_latency: BTreeMap<String, DurationHistogram>,
    node_calls: BTreeMap<(String, &'static str), u64>,
    node_errors: BTreeMap<(String, String), u64>,
}

/// Lock-safe in-process Prometheus metrics collector implementing `SpanSink`.
#[derive(Debug)]
pub struct PrometheusMetricsRegistry {
    service: String,
    started_at: Instant,
    state: Mutex<MetricsState>,
}

impl PrometheusMetricsRegistry {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            started_at: Instant::now(),
            state: Mutex::new(MetricsState::default()),
        }
    }

    /// Renders all collected metrics in Prometheus text exposition format (`0.0.4`).
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(1024);
        let svc = escape_label(&self.service);
        let uptime = self.started_at.elapsed().as_secs_f64();
        let _ = writeln!(
            &mut out,
            "# HELP blok_process_uptime_seconds Seconds since this Blok server booted.\n\
             # TYPE blok_process_uptime_seconds gauge\n\
             blok_process_uptime_seconds{{service=\"{svc}\"}} {uptime:.3}"
        );

        let Ok(guard) = self.state.lock() else {
            return out;
        };
        write_workflow_counters(&mut out, &svc, &guard.workflow_runs);
        write_workflow_histograms(&mut out, &svc, &guard.workflow_latency);
        write_node_counters(&mut out, &svc, &guard.node_calls, &guard.node_errors);
        out
    }
}

const MAX_NODE_ERROR_KEYS: usize = 256;

impl SpanSink for PrometheusMetricsRegistry {
    fn record(&self, span: Span) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let status = if span.ok { "ok" } else { "error" };
        match span.kind {
            UnitKind::Workflow => {
                *state
                    .workflow_runs
                    .entry((span.id.clone(), status))
                    .or_insert(0) += 1;
                state
                    .workflow_latency
                    .entry(span.id)
                    .or_default()
                    .observe(span.ms);
            }
            UnitKind::Node => {
                *state
                    .node_calls
                    .entry((span.id.clone(), status))
                    .or_insert(0) += 1;
                if let Some(code) = span.error {
                    let key = (span.id.clone(), code);
                    let target = if state.node_errors.contains_key(&key)
                        || state.node_errors.len() < MAX_NODE_ERROR_KEYS
                    {
                        key
                    } else {
                        (span.id, "__other__".to_owned())
                    };
                    *state.node_errors.entry(target).or_insert(0) += 1;
                }
            }
        }
    }
}

/// Fan-out `SpanSink` combining multiple opt-in sinks (e.g. Prometheus + OTLP tracing).
pub struct CompositeSpanSink {
    sinks: Vec<Arc<dyn SpanSink>>,
}

impl std::fmt::Debug for CompositeSpanSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompositeSpanSink")
            .field("count", &self.sinks.len())
            .finish_non_exhaustive()
    }
}

impl CompositeSpanSink {
    pub fn new(sinks: Vec<Arc<dyn SpanSink>>) -> Self {
        Self { sinks }
    }
}

impl SpanSink for CompositeSpanSink {
    fn record(&self, span: Span) {
        for sink in &self.sinks {
            sink.record(span.clone());
        }
    }
}

/// Mounts `GET /metrics` serving Prometheus text exposition `0.0.4`.
pub fn metrics_router(registry: Arc<PrometheusMetricsRegistry>) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let reg = Arc::clone(&registry);
            async move { serve_metrics(&reg) }
        }),
    )
}

fn serve_metrics(reg: &PrometheusMetricsRegistry) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        reg.render_prometheus(),
    )
        .into_response()
}

fn write_workflow_counters(
    out: &mut String,
    svc: &str,
    runs: &BTreeMap<(String, &'static str), u64>,
) {
    if runs.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\n# HELP blok_workflow_runs_total Total workflow executions by workflow and status.\n\
         # TYPE blok_workflow_runs_total counter"
    );
    for ((wf, status), count) in runs {
        let wf_lbl = escape_label(wf);
        let _ = writeln!(
            out,
            "blok_workflow_runs_total{{service=\"{svc}\",workflow=\"{wf_lbl}\",status=\"{status}\"}} {count}"
        );
    }
}

fn write_workflow_histograms(
    out: &mut String,
    svc: &str,
    histograms: &BTreeMap<String, DurationHistogram>,
) {
    if histograms.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\n# HELP blok_workflow_duration_ms Workflow execution latency distribution in milliseconds.\n\
         # TYPE blok_workflow_duration_ms histogram"
    );
    for (wf, hist) in histograms {
        let wf_lbl = escape_label(wf);
        for (idx, bound) in LATENCY_BUCKETS_MS.iter().enumerate() {
            let _ = writeln!(
                out,
                "blok_workflow_duration_ms_bucket{{service=\"{svc}\",workflow=\"{wf_lbl}\",le=\"{bound}\"}} {}",
                hist.buckets[idx]
            );
        }
        let _ = writeln!(
            out,
            "blok_workflow_duration_ms_bucket{{service=\"{svc}\",workflow=\"{wf_lbl}\",le=\"+Inf\"}} {}\n\
             blok_workflow_duration_ms_sum{{service=\"{svc}\",workflow=\"{wf_lbl}\"}} {:.3}\n\
             blok_workflow_duration_ms_count{{service=\"{svc}\",workflow=\"{wf_lbl}\"}} {}",
            hist.count, hist.sum_ms, hist.count
        );
    }
}

fn write_node_counters(
    out: &mut String,
    svc: &str,
    calls: &BTreeMap<(String, &'static str), u64>,
    errors: &BTreeMap<(String, String), u64>,
) {
    if !calls.is_empty() {
        let _ = writeln!(
            out,
            "\n# HELP blok_node_calls_total Total node executions by node and status.\n\
             # TYPE blok_node_calls_total counter"
        );
        for ((node, status), count) in calls {
            let n = escape_label(node);
            let _ = writeln!(
                out,
                "blok_node_calls_total{{service=\"{svc}\",node=\"{n}\",status=\"{status}\"}} {count}"
            );
        }
    }
    if !errors.is_empty() {
        let _ = writeln!(
            out,
            "\n# HELP blok_node_errors_total Total node errors by node and BlokError code.\n\
             # TYPE blok_node_errors_total counter"
        );
        for ((node, code), count) in errors {
            let n = escape_label(node);
            let c = escape_label(code);
            let _ = writeln!(
                out,
                "blok_node_errors_total{{service=\"{svc}\",node=\"{n}\",code=\"{c}\"}} {count}"
            );
        }
    }
}

fn escape_label(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
