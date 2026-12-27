//! Prometheus text exposition (`GET /metrics`, ADR 0031).
//!
//! Runs, steps and nodes are recorded from the engine's spans, so a request pays for a few map
//! updates under one lock. Everything else (the durable journal, the trace writer, the database
//! pool, the workers) is read by collectors at scrape time, off the request path. `blok-server`
//! mounts `/metrics` only when the project enables the `metrics` module (`blokctl obs add metrics`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use blok_domain::{BlokError, CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED, Span, UnitKind};
use blok_engine::{
    BlockJournal, DURATION_BOUNDS_MS, Fence, Measure, SpanSink, SqlGateway, SqlResult,
    SqlStatement, SqlTransaction, duration_bucket,
};
use futures::future::BoxFuture;

use node::NodeMetrics;
pub use node::is_metric_name;

mod node;

/// Most label sets one family keeps; past it new ones are counted under `__other__`, so a step key
/// built from data cannot grow the registry without bound.
const MAX_SERIES: usize = 2_000;

/// How long `/metrics` waits for one collector before rendering without it.
const COLLECT_TIMEOUT: Duration = Duration::from_secs(2);

const OTHER: &str = "__other__";

#[derive(Debug, Default, Clone)]
struct Histogram {
    /// Observations per bucket, not cumulative; the last slot is above every bound.
    buckets: [u64; DURATION_BOUNDS_MS.len() + 1],
    sum_ms: f64,
    count: u64,
}

impl Histogram {
    fn observe(&mut self, ms: f64) {
        if let Some(slot) = self.buckets.get_mut(duration_bucket(ms)) {
            *slot += 1;
        }
        self.sum_ms += ms;
        self.count += 1;
    }
}

type Key<const N: usize> = [String; N];

#[derive(Debug, Default)]
struct MetricsState {
    /// workflow, status (`ok` | `error` | `suspended`), code.
    runs: BTreeMap<Key<3>, u64>,
    run_ms: BTreeMap<Key<1>, Histogram>,
    /// workflow, step, node.
    step_ms: BTreeMap<Key<3>, Histogram>,
    step_retries: BTreeMap<Key<3>, u64>,
    /// node, status.
    node_calls: BTreeMap<Key<2>, u64>,
    /// node, code.
    node_errors: BTreeMap<Key<2>, u64>,
    /// The (node, code) pairs the contracts declare, exported at 0 until one happens. Apart from
    /// `node_errors`, so a project with many declared codes never fills its `MAX_SERIES`.
    declared_errors: BTreeSet<Key<2>>,
    /// op (`run` | `read`), status.
    sql_ms: BTreeMap<Key<2>, Histogram>,
    /// What the app's nodes gave (`ctx.metrics`).
    nodes: NodeMetrics,
}

/// The entry for `key`, or for the `__other__` key once the family holds `MAX_SERIES` sets.
fn slot<const N: usize, V: Default>(map: &mut BTreeMap<Key<N>, V>, key: Key<N>) -> &mut V {
    let key = if map.len() >= MAX_SERIES && !map.contains_key(&key) {
        std::array::from_fn(|_| OTHER.to_owned())
    } else {
        key
    };
    map.entry(key).or_default()
}

/// Renders one collector's families at scrape time: database reads, pool and worker gauges.
pub type Collector = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

/// In-process Prometheus registry: a `SpanSink` for runs, steps and nodes, plus scrape-time
/// collectors.
pub struct PrometheusMetricsRegistry {
    service: String,
    started_at: Instant,
    state: Mutex<MetricsState>,
    collectors: Mutex<Vec<Collector>>,
}

impl std::fmt::Debug for PrometheusMetricsRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrometheusMetricsRegistry")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PrometheusMetricsRegistry {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            started_at: Instant::now(),
            state: Mutex::new(MetricsState::default()),
            collectors: Mutex::new(Vec::new()),
        }
    }

    /// Adds families rendered on every scrape, after the span-recorded ones.
    pub fn add_collector(&self, collector: Collector) {
        lock(&self.collectors).push(collector);
    }

    /// Records one `ctx.sql` call (ADR 0020): its time, pool wait included.
    pub fn observe_sql(&self, op: &'static str, ok: bool, ms: f64) {
        let status = if ok { "ok" } else { "error" };
        slot(
            &mut lock(&self.state).sql_ms,
            [op.to_owned(), status.to_owned()],
        )
        .observe(ms);
    }

    /// The span-recorded families in Prometheus text format `0.0.4`, without the collectors.
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(4096);
        let svc = self.service.as_str();
        Family::new(
            &mut out,
            svc,
            "blok_process_uptime_seconds",
            "gauge",
            "Seconds since this Blok server booted.",
        )
        .sample(&[], self.started_at.elapsed().as_secs_f64());
        #[allow(clippy::cast_precision_loss)]
        let in_flight = crate::telemetry::requests_in_flight() as f64;
        Family::new(
            &mut out,
            svc,
            "blok_http_requests_in_flight",
            "gauge",
            "HTTP requests being answered now.",
        )
        .sample(&[], in_flight);
        write_guards(&mut out, svc);
        let state = lock(&self.state);
        write_state(&mut out, svc, &state);
        state.nodes.write(&mut out, svc);
        out
    }

    /// Keeps `names` for the app's gauges a collector renders: no node may measure under them.
    pub fn reserve<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        lock(&self.state).nodes.taken = names.into_iter().map(str::to_owned).collect();
    }

    /// Exports each `(node, code)` a contract declares at 0 from boot. A series born at its first
    /// error has no earlier value, so `increase()` misses that first failure (CORE-36).
    /// Replaces the pairs of an earlier call, so a hot reload drops the nodes it removed.
    pub fn declare_node_errors<'a>(&self, declared: impl IntoIterator<Item = (&'a str, &'a str)>) {
        lock(&self.state).declared_errors = declared
            .into_iter()
            .map(|(node, code)| [node.to_owned(), code.to_owned()])
            .take(MAX_SERIES)
            .collect();
    }

    /// Every family: the span-recorded ones, then each collector's (one that fails or takes longer
    /// than `COLLECT_TIMEOUT` is left out of this scrape and counted).
    pub async fn render(&self) -> String {
        let mut out = self.render_prometheus();
        let collectors = lock(&self.collectors).clone();
        let runs = collectors
            .iter()
            .map(|collect| tokio::time::timeout(COLLECT_TIMEOUT, collect()));
        let mut late = 0_u32;
        for rendered in futures::future::join_all(runs).await {
            match rendered {
                Ok(text) => out.push_str(&text),
                Err(_) => late += 1,
            }
        }
        Family::new(
            &mut out,
            &self.service,
            "blok_metrics_collectors_timed_out",
            "gauge",
            "Collectors this scrape left out because they took longer than 2 s.",
        )
        .sample(&[], f64::from(late));
        out
    }
}

impl SpanSink for PrometheusMetricsRegistry {
    fn record(&self, span: Span) {
        let status = match (&span.ok, span.error.as_deref()) {
            (true, _) => "ok",
            (_, Some(CODE_WORKFLOW_SUSPENDED)) => "suspended",
            (false, Some(CODE_RUN_CANCELLED)) => "cancelled",
            (false, _) => "error",
        };
        let mut state = lock(&self.state);
        if span.kind == UnitKind::Workflow && span.parent.is_none() {
            let code = span.error.clone().unwrap_or_default();
            *slot(&mut state.runs, [span.id.clone(), status.to_owned(), code]) += 1;
            slot(&mut state.run_ms, [span.id]).observe(span.ms);
            return;
        }
        let step = [
            span.parent.clone().unwrap_or_default(),
            step_name(span.key.as_deref()).to_owned(),
            span.id.clone(),
        ];
        if span.attempts > 1 {
            *slot(&mut state.step_retries, step.clone()) += u64::from(span.attempts - 1);
        }
        slot(&mut state.step_ms, step).observe(span.ms);
        if span.kind == UnitKind::Node {
            *slot(&mut state.node_calls, [span.id.clone(), status.to_owned()]) += 1;
            if let Some(code) = span.error {
                *slot(&mut state.node_errors, [span.id, code]) += 1;
            }
        }
    }

    fn measure(&self, measure: Measure) -> Option<String> {
        lock(&self.state).nodes.add(measure)
    }
}

/// A step's name without its `forEach` index (`charge[3]` is `charge`), so items share a series.
pub(crate) fn step_name(key: Option<&str>) -> &str {
    let key = key.unwrap_or_default();
    match key.split_once('[') {
        Some((name, _)) => name,
        None => key,
    }
}

/// Requests a route's guards answered without a new run (`blok_http::guard_metrics`).
fn write_guards(out: &mut String, svc: &str) {
    let counts = blok_http::guard_metrics::guard_counts();
    if counts.is_empty() {
        return;
    }
    let mut family = Family::new(
        out,
        svc,
        "blok_http_guards_total",
        "counter",
        "Requests a route's guard answered: replayed, key_in_use, key_reused, key_missing, rate_limited, invalid_signature, credential_refused.",
    );
    for (route, outcome, count) in &counts {
        #[allow(clippy::cast_precision_loss)]
        family.sample(&[("route", route), ("outcome", outcome)], *count as f64);
    }
}

/// Every declared error at 0, then the ones that happened, so an alert sees the first one.
fn node_errors(state: &MetricsState) -> BTreeMap<Key<2>, u64> {
    let mut errors: BTreeMap<Key<2>, u64> = state
        .declared_errors
        .iter()
        .map(|key| (key.clone(), 0))
        .collect();
    errors.extend(state.node_errors.iter().map(|(k, n)| (k.clone(), *n)));
    errors
}

fn write_state(out: &mut String, svc: &str, state: &MetricsState) {
    write_counter(
        out,
        svc,
        (
            "blok_workflow_runs_total",
            "Workflow executions by outcome and error code; a durable run counts once per resume.",
        ),
        ["workflow", "status", "code"],
        &state.runs,
    );
    write_histogram(
        out,
        svc,
        (
            "blok_workflow_duration_ms",
            "Workflow execution time in milliseconds.",
        ),
        ["workflow"],
        &state.run_ms,
    );
    write_histogram(
        out,
        svc,
        (
            "blok_step_duration_ms",
            "Step execution time in milliseconds, retries included.",
        ),
        ["workflow", "step", "node"],
        &state.step_ms,
    );
    write_counter(
        out,
        svc,
        (
            "blok_step_retries_total",
            "Attempts past the first that steps took.",
        ),
        ["workflow", "step", "node"],
        &state.step_retries,
    );
    write_counter(
        out,
        svc,
        ("blok_node_calls_total", "Node executions by outcome."),
        ["node", "status"],
        &state.node_calls,
    );
    write_counter(
        out,
        svc,
        ("blok_node_errors_total", "Node errors by error code."),
        ["node", "code"],
        &node_errors(state),
    );
    write_histogram(
        out,
        svc,
        (
            "blok_sql_duration_ms",
            "ctx.sql call time in milliseconds, pool wait included.",
        ),
        ["op", "status"],
        &state.sql_ms,
    );
}

fn write_counter<const N: usize>(
    out: &mut String,
    svc: &str,
    (name, help): (&str, &str),
    names: [&str; N],
    map: &BTreeMap<Key<N>, u64>,
) {
    if map.is_empty() {
        return;
    }
    let mut family = Family::new(out, svc, name, "counter", help);
    for (values, count) in map {
        #[allow(clippy::cast_precision_loss)]
        family.sample(&zip_labels(&names, values), *count as f64);
    }
}

fn write_histogram<const N: usize>(
    out: &mut String,
    svc: &str,
    (name, help): (&str, &str),
    names: [&str; N],
    map: &BTreeMap<Key<N>, Histogram>,
) {
    if map.is_empty() {
        return;
    }
    let _ = write!(out, "# HELP {name} {help}\n# TYPE {name} histogram\n");
    for (values, hist) in map {
        let labels = render_labels(svc, &zip_labels(&names, values));
        write_histogram_series(out, name, &labels, hist);
    }
}

fn write_histogram_series(out: &mut String, name: &str, labels: &str, hist: &Histogram) {
    let mut cumulative = 0_u64;
    for (bound, count) in DURATION_BOUNDS_MS.iter().zip(hist.buckets) {
        cumulative += count;
        let _ = writeln!(out, "{name}_bucket{{{labels},le=\"{bound}\"}} {cumulative}");
    }
    let _ = write!(
        out,
        "{name}_bucket{{{labels},le=\"+Inf\"}} {}\n{name}_sum{{{labels}}} {:.3}\n{name}_count{{{labels}}} {}\n",
        hist.count, hist.sum_ms, hist.count
    );
}

fn zip_labels<'a, const N: usize>(
    names: &[&'a str; N],
    values: &'a Key<N>,
) -> Vec<(&'a str, &'a str)> {
    names
        .iter()
        .zip(values.iter())
        .map(|(name, value)| (*name, value.as_str()))
        .collect()
}

fn render_labels(svc: &str, labels: &[(&str, &str)]) -> String {
    let mut out = format!("service=\"{}\"", escape_label(svc));
    // An empty label is the same series as no label in Prometheus: a run that succeeded has no `code`.
    for (name, value) in labels.iter().filter(|(_, value)| !value.is_empty()) {
        let _ = write!(out, ",{name}=\"{}\"", escape_label(value));
    }
    out
}

/// One metric family written in Prometheus text format: its `HELP` and `TYPE`, then samples.
#[derive(Debug)]
pub struct Family<'a> {
    out: &'a mut String,
    service: &'a str,
    name: &'a str,
}

impl<'a> Family<'a> {
    pub fn new(
        out: &'a mut String,
        service: &'a str,
        name: &'a str,
        kind: &str,
        help: &str,
    ) -> Self {
        let _ = write!(out, "# HELP {name} {help}\n# TYPE {name} {kind}\n");
        Self { out, service, name }
    }

    /// One sample; every sample carries the `service` label first.
    pub fn sample(&mut self, labels: &[(&str, &str)], value: f64) -> &mut Self {
        let _ = writeln!(
            self.out,
            "{}{{{}}} {value}",
            self.name,
            render_labels(self.service, labels)
        );
        self
    }
}

/// `SqlGateway` decorator timing every `ctx.sql` call into `blok_sql_duration_ms`: `op` is `run`,
/// `read`, `tx` (a list inside a `transaction` block) or `commit` (the block's commit).
pub struct MeteredSqlGateway {
    inner: Arc<dyn SqlGateway>,
    metrics: Arc<PrometheusMetricsRegistry>,
}

impl std::fmt::Debug for MeteredSqlGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeteredSqlGateway").finish_non_exhaustive()
    }
}

impl MeteredSqlGateway {
    pub fn new(inner: Arc<dyn SqlGateway>, metrics: Arc<PrometheusMetricsRegistry>) -> Self {
        Self { inner, metrics }
    }
}

fn observe<T>(
    metrics: &PrometheusMetricsRegistry,
    op: &'static str,
    start: Instant,
    result: &Result<T, BlokError>,
) {
    metrics.observe_sql(op, result.is_ok(), start.elapsed().as_secs_f64() * 1000.0);
}

#[async_trait]
impl SqlGateway for MeteredSqlGateway {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let start = Instant::now();
        let result = self.inner.run(statements).await;
        observe(&self.metrics, "run", start, &result);
        result
    }

    async fn run_unflushed(&self, statement: &SqlStatement) -> Result<SqlResult, BlokError> {
        let start = Instant::now();
        let result = self.inner.run_unflushed(statement).await;
        observe(&self.metrics, "run", start, &result);
        result
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let start = Instant::now();
        let result = self.inner.read(statements).await;
        observe(&self.metrics, "read", start, &result);
        result
    }

    async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
        let inner = self.inner.begin().await?;
        Ok(Arc::new(MeteredTransaction {
            inner,
            metrics: Arc::clone(&self.metrics),
        }))
    }

    async fn publish(&self, channel: &str, payload: &serde_json::Value) -> Result<(), BlokError> {
        self.inner.publish(channel, payload).await
    }

    fn store_addr(&self) -> *const () {
        self.inner.store_addr()
    }
}

/// The transaction of a `transaction` block (ADR 0027), timed like the gateway that opened it.
struct MeteredTransaction {
    inner: Arc<dyn SqlTransaction>,
    metrics: Arc<PrometheusMetricsRegistry>,
}

#[async_trait]
impl SqlTransaction for MeteredTransaction {
    async fn run(
        &self,
        statements: &[SqlStatement],
        read_only: bool,
    ) -> Result<Vec<SqlResult>, BlokError> {
        let start = Instant::now();
        let result = self.inner.run(statements, read_only).await;
        observe(&self.metrics, "tx", start, &result);
        result
    }

    async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
        let start = Instant::now();
        let result = self.inner.commit(journal).await;
        observe(&self.metrics, "commit", start, &result);
        result
    }

    async fn rollback(&self) -> Result<(), BlokError> {
        self.inner.rollback().await
    }

    async fn publish(&self, channel: &str, payload: &serde_json::Value) -> Result<(), BlokError> {
        self.inner.publish(channel, payload).await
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

    fn measure(&self, measure: Measure) -> Option<String> {
        let told = self.sinks.iter().map(|sink| sink.measure(measure.clone()));
        told.fold(None, Option::or)
    }
}

/// Mounts `GET /metrics` serving Prometheus text exposition `0.0.4`.
pub fn metrics_router(registry: Arc<PrometheusMetricsRegistry>) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let reg = Arc::clone(&registry);
            async move { serve_metrics(reg.render().await) }
        }),
    )
}

fn serve_metrics(body: String) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

fn escape_label(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(kind: UnitKind, id: &str, parent: Option<&str>, key: Option<&str>) -> Span {
        Span {
            id: id.to_owned(),
            kind,
            parent: parent.map(str::to_owned),
            key: key.map(str::to_owned),
            ms: 7.0,
            attempts: 1,
            ok: true,
            error: None,
            path: None,
            within: None,
            branch: None,
        }
    }

    #[test]
    fn runs_steps_retries_and_errors_get_their_series() {
        let reg = PrometheusMetricsRegistry::new("gw");
        reg.record(span(UnitKind::Workflow, "pay", None, None));
        reg.record(Span {
            ok: false,
            error: Some("card_declined".to_owned()),
            ..span(UnitKind::Workflow, "pay", None, None)
        });
        reg.record(Span {
            ok: false,
            error: Some(CODE_WORKFLOW_SUSPENDED.to_owned()),
            ..span(UnitKind::Workflow, "pay", None, None)
        });
        reg.record(Span {
            attempts: 3,
            ms: 1_200.0,
            ..span(
                UnitKind::Node,
                "psp/charge@1",
                Some("pay"),
                Some("charge[4]"),
            )
        });
        reg.observe_sql("run", true, 0.4);
        let text = reg.render_prometheus();
        for line in [
            r#"blok_workflow_runs_total{service="gw",workflow="pay",status="ok"} 1"#,
            r#"blok_workflow_runs_total{service="gw",workflow="pay",status="error",code="card_declined"} 1"#,
            r#"blok_workflow_runs_total{service="gw",workflow="pay",status="suspended",code="workflow_suspended"} 1"#,
            r#"blok_workflow_duration_ms_count{service="gw",workflow="pay"} 3"#,
            r#"blok_step_retries_total{service="gw",workflow="pay",step="charge",node="psp/charge@1"} 2"#,
            r#"blok_step_duration_ms_bucket{service="gw",workflow="pay",step="charge",node="psp/charge@1",le="1000"} 0"#,
            r#"blok_step_duration_ms_bucket{service="gw",workflow="pay",step="charge",node="psp/charge@1",le="2500"} 1"#,
            r#"blok_node_calls_total{service="gw",node="psp/charge@1",status="ok"} 1"#,
            r#"blok_sql_duration_ms_bucket{service="gw",op="run",status="ok",le="1"} 1"#,
        ] {
            assert!(text.contains(line), "missing {line} in\n{text}");
        }
    }

    #[test]
    fn declared_errors_are_zero_until_they_happen_and_stay_out_of_the_cap() {
        let reg = PrometheusMetricsRegistry::new("gw");
        reg.declare_node_errors([("old/node@1", "gone")]);
        reg.declare_node_errors([
            ("psp/charge@1", "card_declined"),
            ("psp/charge@1", "timeout"),
        ]);
        reg.record(Span {
            ok: false,
            error: Some("card_declined".to_owned()),
            ..span(UnitKind::Node, "psp/charge@1", Some("pay"), Some("charge"))
        });
        let text = reg.render_prometheus();
        for line in [
            r#"blok_node_errors_total{service="gw",node="psp/charge@1",code="card_declined"} 1"#,
            r#"blok_node_errors_total{service="gw",node="psp/charge@1",code="timeout"} 0"#,
        ] {
            assert!(text.contains(line), "missing {line} in\n{text}");
        }
        assert!(!text.contains("old/node@1"), "{text}");
        assert_eq!(lock(&reg.state).node_errors.len(), 1);
    }

    #[test]
    fn a_family_past_its_series_cap_counts_new_sets_as_other() {
        let reg = PrometheusMetricsRegistry::new("gw");
        for n in 0..=MAX_SERIES {
            reg.record(span(UnitKind::Workflow, &format!("wf{n}"), None, None));
        }
        let text = reg.render_prometheus();
        assert!(text.contains(r#"workflow="__other__",status="__other__",code="__other__"} 1"#));
    }

    #[tokio::test]
    async fn collectors_render_after_spans_and_a_slow_one_is_left_out() {
        let reg = PrometheusMetricsRegistry::new("gw");
        reg.add_collector(Arc::new(|| {
            Box::pin(async {
                let mut out = String::new();
                Family::new(&mut out, "gw", "blok_x", "gauge", "x").sample(&[("a", "b\"c")], 2.0);
                out
            })
        }));
        reg.add_collector(Arc::new(|| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_mins(1)).await;
                String::new()
            })
        }));
        let text = reg.render().await;
        assert!(
            text.contains("blok_x{service=\"gw\",a=\"b\\\"c\"} 2"),
            "{text}"
        );
        assert!(text.contains("blok_metrics_collectors_timed_out{service=\"gw\"} 1"));
    }

    struct FakeDb;

    #[async_trait]
    impl SqlGateway for FakeDb {
        async fn run(&self, _: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            Ok(Vec::new())
        }
        async fn read(&self, _: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            Ok(Vec::new())
        }
        async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
            Ok(Arc::new(FakeDb))
        }
    }

    #[async_trait]
    impl SqlTransaction for FakeDb {
        async fn run(&self, _: &[SqlStatement], _: bool) -> Result<Vec<SqlResult>, BlokError> {
            Ok(Vec::new())
        }
        async fn commit(&self, _: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
            Ok(())
        }
        async fn rollback(&self) -> Result<(), BlokError> {
            Ok(())
        }
    }

    /// Without its own `begin`, the decorator fell back to the port's default, which refuses every
    /// `transaction` block whenever metrics were on.
    #[tokio::test]
    async fn a_metered_database_still_opens_transaction_blocks_and_times_them() {
        let reg = Arc::new(PrometheusMetricsRegistry::new("gw"));
        let inner: Arc<dyn SqlGateway> = Arc::new(FakeDb);
        let db = MeteredSqlGateway::new(Arc::clone(&inner), Arc::clone(&reg));
        // The engine finds the journal's store under the timer (ADR 0027 §4).
        assert!(std::ptr::addr_eq(db.store_addr(), Arc::as_ptr(&inner)));
        let tx = db.begin().await.unwrap();
        tx.run(&[], false).await.unwrap();
        tx.commit(None).await.unwrap();
        let text = reg.render_prometheus();
        for op in ["tx", "commit"] {
            let line =
                format!("blok_sql_duration_ms_count{{service=\"gw\",op=\"{op}\",status=\"ok\"}} 1");
            assert!(text.contains(&line), "{line} missing from:\n{text}");
        }
    }
}
