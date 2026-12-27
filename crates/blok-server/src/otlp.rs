//! OTLP/HTTP JSON trace export (ADR 0031): a run is one trace, with one span per execution of the
//! run (the first, and each resume) and one span per step under it.
//!
//! `OtlpTraceStore` wraps the run history (`TraceStore`): the engine saves a finished run and then
//! its spans, so the exporter sees every span with its run id. On the request path a save only
//! pushes the row onto a bounded queue; one export a batch window later encodes and sends it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED, UnitKind};
use blok_engine::{
    DeletedRuns, ExternalSpan, PathStep, RunPage, RunRow, RunSearch, RunState, TraceQuery,
    TraceRun, TraceSpan, TraceStore, is_try,
};

use crate::telemetry::incoming_trace;
use crate::trace_context::{TraceContext, run_trace_id, step_span_id};

/// Spans per POST, and the longest a span waits for its batch to fill.
const BATCH: usize = 512;
const BATCH_WINDOW: Duration = Duration::from_secs(1);
/// Rows waiting for the exporter; past it new ones are dropped and counted.
const QUEUE: usize = 16_384;
/// Runs whose execution the exporter remembers, to parent the steps saved right after them.
const RECENT_RUNS: usize = 4_096;

/// Unsampled runs whose steps may still show a retry or a failure, which exports them after all.
const HELD_RUNS: usize = 256;

/// Which runs leave as traces: `OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`, applied when a
/// run is over, so one that failed, or needed a retry, is always exported (CORE-2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TraceSampling(f64);

impl TraceSampling {
    pub const ALL: Self = Self(1.0);

    /// The ratio of successful runs to export, by the standard names: `always_on` (the default),
    /// `always_off` (only failed and retried runs) and `traceidratio` with its argument, each also
    /// as `parentbased_*`. A run whose caller sampled its trace is always exported.
    pub fn from_names(sampler: Option<&str>, arg: Option<&str>) -> Result<Self, String> {
        let sampler = sampler.map(str::trim).filter(|s| !s.is_empty());
        let name = sampler.unwrap_or("always_on");
        match name.strip_prefix("parentbased_").unwrap_or(name) {
            "always_on" => Ok(Self::ALL),
            "always_off" => Ok(Self(0.0)),
            "traceidratio" => arg
                .map_or(Ok(1.0), |arg| arg.trim().parse::<f64>())
                .ok()
                .filter(|ratio| (0.0..=1.0).contains(ratio))
                .map(Self)
                .ok_or_else(|| "OTEL_TRACES_SAMPLER_ARG must be from 0 to 1".to_owned()),
            _ => Err(format!("OTEL_TRACES_SAMPLER \"{name}\" is not known")),
        }
    }

    /// Whether to export a run that succeeded (a waiting one so far): every execution of one run
    /// gets the same answer, since all share its trace id.
    fn keeps(self, run: &TraceRun, incoming: Option<TraceContext>) -> bool {
        if self.0 >= 1.0 || incoming.is_some_and(|caller| caller.sampled) {
            return true;
        }
        let trace_id = incoming.map_or_else(|| run_trace_id(&run.run_id), |c| c.trace_id);
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let place = spread(trace_id as u64) as f64 / u64::MAX as f64;
        place < self.0
    }
}

/// A run's trace id is an FNV hash, whose high bits follow the id's first characters: mixed
/// (`MurmurHash3`'s finalizer), so that a ratio keeps that share of runs with ids alike.
const fn spread(mut bits: u64) -> u64 {
    bits = (bits ^ (bits >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    bits = (bits ^ (bits >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    bits ^ (bits >> 33)
}

/// Runs the sampler left out, with their steps, until a step changes its mind or newer runs push
/// them out.
#[derive(Default)]
struct HeldRuns {
    by_id: HashMap<String, Vec<Item>>,
    order: VecDeque<String>,
}

impl HeldRuns {
    fn hold(&mut self, run_id: &str, run: Item) {
        if self.order.len() >= HELD_RUNS
            && let Some(old) = self.order.pop_front()
        {
            self.by_id.remove(&old);
        }
        if self.by_id.insert(run_id.to_owned(), vec![run]).is_none() {
            self.order.push_back(run_id.to_owned());
        }
    }

    fn release(&mut self, run_id: &str) -> Vec<Item> {
        self.order.retain(|held| held != run_id);
        self.by_id.remove(run_id).unwrap_or_default()
    }
}

/// What the exporter sent, dropped because its queue was full, and failed to deliver.
#[derive(Debug, Default)]
pub struct OtlpStats {
    pub exported: AtomicU64,
    pub dropped: AtomicU64,
    pub failed: AtomicU64,
}

enum Item {
    Run(TraceRun, Option<TraceContext>),
    Span(TraceSpan),
}

/// `TraceStore` decorator exporting every saved run and span to `{endpoint}/v1/traces`.
pub struct OtlpTraceStore {
    inner: Arc<dyn TraceStore>,
    queue: Arc<Queue>,
}

impl std::fmt::Debug for OtlpTraceStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtlpTraceStore")
            .field("stats", &self.queue.stats)
            .finish_non_exhaustive()
    }
}

impl OtlpTraceStore {
    /// Wraps `inner`; exports run on the Tokio runtime of the saves.
    pub fn spawn(
        inner: Arc<dyn TraceStore>,
        service: impl Into<String>,
        endpoint: &str,
        sampling: TraceSampling,
    ) -> Result<Self, BlokError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| BlokError::unexpected(format!("otlp client: {e}"), "otlp"))?;
        let stats = Arc::new(OtlpStats::default());
        let exporter = Exporter {
            service: service.into(),
            url: format!("{}/v1/traces", endpoint.trim_end_matches('/')),
            client,
            stats: Arc::clone(&stats),
            recent: RecentRuns::default(),
            sampling,
            held: HeldRuns::default(),
            spans: String::new(),
            count: 0,
        };
        let queue = Queue {
            items: Mutex::new(Vec::new()),
            exporter: tokio::sync::Mutex::new(exporter),
            stats,
        };
        Ok(Self {
            inner,
            queue: Arc::new(queue),
        })
    }

    pub fn stats(&self) -> Arc<OtlpStats> {
        Arc::clone(&self.queue.stats)
    }

    fn enqueue(&self, item: Item) {
        let (first, full) = {
            let mut items = lock(&self.queue.items);
            if items.len() >= QUEUE {
                self.queue.stats.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            items.push(item);
            (items.len() == 1, items.len() == BATCH)
        };
        // The first row schedules the export a window later; a full batch goes now. Rows between
        // ride with the export already scheduled.
        if first || full {
            let queue = Arc::clone(&self.queue);
            tokio::spawn(async move {
                if first {
                    tokio::time::sleep(BATCH_WINDOW).await;
                }
                queue.export().await;
            });
        }
    }
}

impl OtlpTraceStore {
    /// The run's own span stands for its top-level workflow span.
    fn enqueue_span(&self, span: &TraceSpan) {
        let own = span.span.kind == UnitKind::Workflow && span.span.parent.is_none();
        if !own && !is_try(&span.run_id) {
            self.enqueue(Item::Span(span.clone()));
        }
    }
}

#[async_trait]
impl TraceStore for OtlpTraceStore {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
        if !is_try(&run.run_id) {
            self.enqueue(Item::Run(run.clone(), incoming_trace()));
        }
        self.inner.save_run(run).await
    }

    async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError> {
        self.enqueue_span(span);
        self.inner.save_span(span).await
    }

    async fn save_whole_run(&self, run: TraceRun, spans: Vec<TraceSpan>) -> Result<(), BlokError> {
        self.enqueue(Item::Run(run.clone(), incoming_trace()));
        for span in &spans {
            self.enqueue_span(span);
        }
        self.inner.save_whole_run(run, spans).await
    }

    async fn query_runs(&self, query: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
        self.inner.query_runs(query).await
    }

    async fn get_spans(&self, run_id: &str) -> Result<Vec<TraceSpan>, BlokError> {
        self.inner.get_spans(run_id).await
    }

    async fn search_runs(&self, search: &RunSearch) -> Result<RunPage, BlokError> {
        self.inner.search_runs(search).await
    }

    async fn count_runs(&self, search: &RunSearch) -> Result<BTreeMap<RunState, u64>, BlokError> {
        self.inner.count_runs(search).await
    }

    async fn run_paths(
        &self,
        runs: &[RunRow],
    ) -> Result<BTreeMap<String, Vec<PathStep>>, BlokError> {
        self.inner.run_paths(runs).await
    }

    async fn delete_runs(&self, ids: &[String], now_ms: u64) -> Result<DeletedRuns, BlokError> {
        self.inner.delete_runs(ids, now_ms).await
    }

    async fn save_external_spans(&self, spans: &[ExternalSpan]) -> Result<(), BlokError> {
        self.inner.save_external_spans(spans).await
    }

    async fn external_spans(
        &self,
        trace_id: &str,
        limit: u32,
    ) -> Result<Vec<ExternalSpan>, BlokError> {
        self.inner.external_spans(trace_id, limit).await
    }

    /// Sends what is queued (waiting up to 5 s), then flushes the wrapped store.
    async fn flush(&self) -> Result<(), BlokError> {
        // Its own task: a timeout must not drop rows the export already took from the queue.
        let queue = Arc::clone(&self.queue);
        let export = tokio::spawn(async move { queue.export().await });
        let _ = tokio::time::timeout(Duration::from_secs(5), export).await;
        self.inner.flush().await
    }
}

/// Rows waiting for the exporter. As in the run-history writer, the first row into an empty queue
/// schedules one export a batch window later, so a saved span costs a push and no task wake-up.
struct Queue {
    items: Mutex<Vec<Item>>,
    /// One export at a time, so a run is seen before its steps.
    exporter: tokio::sync::Mutex<Exporter>,
    stats: Arc<OtlpStats>,
}

impl Queue {
    /// Sends every queued row, in order, in batches of `BATCH`.
    async fn export(&self) {
        let mut exporter = self.exporter.lock().await;
        let items = std::mem::take(&mut *lock(&self.items));
        for item in items {
            for item in exporter.sampled(item) {
                exporter.take(item);
                if exporter.count == BATCH {
                    exporter.send().await;
                }
            }
        }
        exporter.send().await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The executions the exporter saw last: run id to start and incoming context.
#[derive(Default)]
struct RecentRuns {
    by_id: HashMap<String, (u64, Option<TraceContext>)>,
    order: VecDeque<String>,
}

impl RecentRuns {
    fn insert(&mut self, run: &TraceRun, incoming: Option<TraceContext>) {
        if self.order.len() >= RECENT_RUNS
            && let Some(old) = self.order.pop_front()
        {
            self.by_id.remove(&old);
        }
        self.order.push_back(run.run_id.clone());
        self.by_id
            .insert(run.run_id.clone(), (run.started_at_ms, incoming));
    }

    /// The trace and parent span of a step of `run_id`; a step whose run was not seen becomes a
    /// root span of the run's own trace.
    fn parent_of(&self, run_id: &str) -> (u128, Option<u64>) {
        match self.by_id.get(run_id) {
            Some((started, incoming)) => {
                let seg = TraceContext::for_segment(*incoming, run_id, *started);
                (seg.trace_id, Some(seg.span_id))
            }
            None => (run_trace_id(run_id), None),
        }
    }
}

struct Exporter {
    service: String,
    url: String,
    client: reqwest::Client,
    stats: Arc<OtlpStats>,
    recent: RecentRuns,
    sampling: TraceSampling,
    held: HeldRuns,
    /// The batch being built: `count` span objects separated by commas.
    spans: String,
    count: usize,
}

/// Whether an execution stopped with this code because it waits or somebody stopped the run.
fn on_purpose(code: Option<&str>) -> bool {
    matches!(code, Some(CODE_WORKFLOW_SUSPENDED | CODE_RUN_CANCELLED))
}

impl Exporter {
    /// What `item` lets out: itself, nothing when its run is not sampled, or the whole run held
    /// so far once a step of it failed or ran again.
    fn sampled(&mut self, item: Item) -> Vec<Item> {
        match item {
            Item::Run(run, incoming) => {
                if (!run.ok && !on_purpose(run.error_code.as_deref()))
                    || self.sampling.keeps(&run, incoming)
                {
                    return vec![Item::Run(run, incoming)];
                }
                let run_id = run.run_id.clone();
                self.held.hold(&run_id, Item::Run(run, incoming));
                Vec::new()
            }
            Item::Span(span) => {
                let Some(held) = self.held.by_id.get_mut(&span.run_id) else {
                    return vec![Item::Span(span)];
                };
                let run_id = span.run_id.clone();
                let failed = !span.span.ok && !on_purpose(span.span.error.as_deref());
                let telling = span.span.attempts > 1 || failed;
                held.push(Item::Span(span));
                if telling {
                    self.held.release(&run_id)
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn take(&mut self, item: Item) {
        if self.count > 0 {
            self.spans.push(',');
        }
        self.count += 1;
        match item {
            Item::Run(run, incoming) => {
                self.recent.insert(&run, incoming);
                write_run(&mut self.spans, &run, incoming);
            }
            Item::Span(span) => {
                let parent = self.recent.parent_of(&span.run_id);
                write_step(&mut self.spans, &span, parent);
            }
        }
    }

    async fn send(&mut self) {
        if self.count == 0 {
            return;
        }
        let count = self.count as u64;
        let body = otlp_request(&self.service, &self.spans);
        self.spans.clear();
        self.count = 0;
        let request = self
            .client
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        let delivered = match request.send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        };
        let counter = if delivered {
            &self.stats.exported
        } else {
            &self.stats.failed
        };
        counter.fetch_add(count, Ordering::Relaxed);
    }
}

/// An OTLP/HTTP JSON `ExportTraceServiceRequest` around `spans`, span objects separated by commas.
pub fn otlp_request(service: &str, spans: &str) -> String {
    let mut out = String::with_capacity(spans.len() + 256);
    out.push_str(r#"{"resourceSpans":[{"resource":{"attributes":["#);
    write_attr(&mut out, "service.name", service);
    out.push(',');
    write_attr(&mut out, "telemetry.sdk.name", "blok");
    let _ = write!(
        out,
        r#"]}},"scopeSpans":[{{"scope":{{"name":"blok.engine","version":"{}"}},"spans":["#,
        env!("CARGO_PKG_VERSION")
    );
    out.push_str(spans);
    out.push_str("]}]}]}");
    out
}

/// Writes one execution of a run: the run's trace (or the incoming one) and a span per execution.
pub fn write_run(out: &mut String, run: &TraceRun, incoming: Option<TraceContext>) {
    let seg = TraceContext::for_segment(incoming, &run.run_id, run.started_at_ms);
    let start_ns = run.started_at_ms.saturating_mul(1_000_000);
    let code = run.error_code.as_deref();
    let attributes = [
        ("blok.run_id", run.run_id.as_str()),
        ("blok.workflow", run.workflow_id.as_str()),
        ("blok.error.code", code.unwrap_or_default()),
    ];
    SpanOut {
        trace_id: seg.trace_id,
        span_id: seg.span_id,
        parent: incoming.map(|c| c.span_id),
        name: &run.workflow_id,
        // SERVER: an execution is the app handling one request, cron tick or job, which is what
        // trace backends list as requests (Application Insights' `requests` table); with
        // INTERNAL, a run that arrived without a `traceparent` showed only as dependencies.
        kind: 2,
        start_ns,
        end_ns: start_ns.saturating_add(ms_to_ns(run.duration_ms)),
        attributes: &attributes[..if code.is_some() { 3 } else { 2 }],
        attempts: None,
        ok: run.ok,
        code,
    }
    .write(out);
}

/// Writes one step of a run, a child of the run's execution span (`parent`); a step inside a
/// sub-workflow is a child of that sub-workflow step's span instead (ADR 0035).
pub fn write_step(out: &mut String, saved: &TraceSpan, (trace_id, segment): (u128, Option<u64>)) {
    let span = &saved.span;
    let (span_id, parent) = step_ids(saved, segment);
    let workflow = span.parent.as_deref().unwrap_or_default();
    let key = span.key.as_deref().unwrap_or(&span.id);
    let end_ns = saved.recorded_at_ms.saturating_mul(1_000_000);
    let code = span.error.as_deref();
    let attributes = [
        ("blok.run_id", saved.run_id.as_str()),
        ("blok.workflow", workflow),
        ("blok.step", key),
        ("blok.node", span.id.as_str()),
        ("blok.error.code", code.unwrap_or_default()),
    ];
    SpanOut {
        trace_id,
        span_id,
        parent,
        name: key,
        kind: 1,
        start_ns: end_ns.saturating_sub(ms_to_ns(span.ms)),
        end_ns,
        attributes: &attributes[..if code.is_some() { 5 } else { 4 }],
        attempts: Some(span.attempts),
        ok: span.ok,
        code,
    }
    .write(out);
}

/// The span id of a step of one execution (`segment`) of its run, and its parent's: the
/// execution's span, or the sub-workflow step it ran inside (ADR 0035). Studio's trace view
/// (CLOUD-15) uses the same ids the exporter writes, so outside spans find their parents.
pub fn step_ids(saved: &TraceSpan, segment: Option<u64>) -> (u64, Option<u64>) {
    let span = &saved.span;
    let parent = match &span.within {
        Some(call) => Some(call_span_id(&saved.run_id, segment, call)),
        None => segment,
    };
    let workflow = span.parent.as_deref().unwrap_or_default();
    let key = span.key.as_deref().unwrap_or(&span.id);
    let span_id = match (&span.kind, &span.path) {
        // Its steps end before it and name it by path, so its id comes from the path alone.
        (UnitKind::Workflow, Some(path)) => call_span_id(&saved.run_id, segment, path),
        _ => step_span_id(&saved.run_id, workflow, key, &span.id, saved.recorded_at_ms),
    };
    (span_id, parent)
}

/// The span id of the sub-workflow step at `path` in one execution (`segment`) of a run.
fn call_span_id(run_id: &str, segment: Option<u64>, path: &str) -> u64 {
    let segment = format!("{:016x}", segment.unwrap_or_default());
    step_span_id(run_id, "blok.call", path, &segment, 0)
}

/// One OTLP span, written straight into a batch's body: a span costs a few `write!`s into one
/// growing `String`, not a tree of `serde_json::Value` (about 60 allocations a span, which cost
/// most of tracing's CPU; ADR 0031, Measurements).
struct SpanOut<'a> {
    trace_id: u128,
    span_id: u64,
    parent: Option<u64>,
    name: &'a str,
    /// 1 internal, 2 server (the execution of an incoming request).
    kind: u8,
    start_ns: u64,
    end_ns: u64,
    attributes: &'a [(&'a str, &'a str)],
    attempts: Option<u32>,
    ok: bool,
    code: Option<&'a str>,
}

impl SpanOut<'_> {
    fn write(&self, out: &mut String) {
        let _ = write!(
            out,
            r#"{{"traceId":"{:032x}","spanId":"{:016x}","parentSpanId":""#,
            self.trace_id, self.span_id
        );
        if let Some(parent) = self.parent {
            let _ = write!(out, "{parent:016x}");
        }
        out.push_str(r#"","name":"#);
        write_str(out, self.name);
        let _ = write!(
            out,
            r#","kind":{},"startTimeUnixNano":"{}","endTimeUnixNano":"{}","attributes":["#,
            self.kind, self.start_ns, self.end_ns
        );
        for (i, (key, value)) in self.attributes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_attr(out, key, value);
        }
        if let Some(attempts) = self.attempts {
            let _ = write!(
                out,
                r#",{{"key":"blok.attempts","value":{{"intValue":"{attempts}"}}}}"#
            );
        }
        // Status: ok 1, error 2 with its code; one that waits or was stopped is left unset.
        match (self.ok, self.code) {
            (true, _) => out.push_str(r#"],"status":{"code":1}}"#),
            (false, code) if on_purpose(code) => out.push_str(r#"],"status":{"code":0}}"#),
            (false, code) => {
                out.push_str(r#"],"status":{"code":2,"message":"#);
                write_str(out, code.unwrap_or_default());
                out.push_str("}}");
            }
        }
    }
}

fn write_attr(out: &mut String, key: &str, value: &str) {
    out.push_str(r#"{"key":"#);
    write_str(out, key);
    out.push_str(r#","value":{"stringValue":"#);
    write_str(out, value);
    out.push_str("}}");
}

/// A JSON string literal: quotes, backslashes and control characters escaped.
fn write_str(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn ms_to_ns(ms: f64) -> u64 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ns = (ms.max(0.0) * 1_000_000.0) as u64;
    ns
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::Router;
    use axum::routing::post;
    use blok_domain::Span;

    use serde_json::Value;

    use super::*;

    #[derive(Default)]
    struct Memory(Mutex<Vec<String>>);

    #[async_trait]
    impl TraceStore for Memory {
        async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
            self.0.lock().unwrap().push(run.run_id.clone());
            Ok(())
        }
        async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError> {
            self.0.lock().unwrap().push(span.span.id.clone());
            Ok(())
        }
        async fn query_runs(&self, _: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
            Ok(Vec::new())
        }
        async fn get_spans(&self, _: &str) -> Result<Vec<TraceSpan>, BlokError> {
            Ok(Vec::new())
        }
    }

    fn step(
        run_id: &str,
        kind: UnitKind,
        id: &str,
        parent: Option<&str>,
        key: Option<&str>,
    ) -> TraceSpan {
        TraceSpan {
            values: None,
            run_id: run_id.to_owned(),
            span: Span {
                id: id.to_owned(),
                kind,
                parent: parent.map(str::to_owned),
                key: key.map(str::to_owned),
                ms: 3.0,
                attempts: 1,
                ok: true,
                error: None,
                path: None,
                within: None,
                branch: None,
            },
            recorded_at_ms: 1_000,
        }
    }

    /// A collector on a local port that keeps every request body it gets.
    async fn collector() -> (String, Arc<Mutex<Vec<Value>>>) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&got);
        let app = Router::new().route(
            "/v1/traces",
            post(move |axum::Json(body): axum::Json<Value>| {
                let sink = Arc::clone(&sink);
                async move { sink.lock().unwrap().push(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}"), got)
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn a_run_is_one_trace_with_a_span_per_step_under_its_execution() {
        let (endpoint, got) = collector().await;
        let inner = Arc::new(Memory::default());
        let store = OtlpTraceStore::spawn(
            Arc::clone(&inner) as Arc<dyn TraceStore>,
            "gw",
            &endpoint,
            TraceSampling::ALL,
        )
        .unwrap();
        let incoming =
            TraceContext::parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        let run = TraceRun {
            run_id: "run_a".to_owned(),
            workflow_id: "pay".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 9.0,
            started_at_ms: 991,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        let save = async {
            store.save_run(&run).await.unwrap();
            store
                .save_span(&step(
                    "run_a",
                    UnitKind::Node,
                    "psp/charge@1",
                    Some("pay"),
                    Some("charge"),
                ))
                .await
                .unwrap();
            store
                .save_span(&step("run_a", UnitKind::Workflow, "pay", None, None))
                .await
                .unwrap();
        };
        crate::telemetry::with_trace(incoming, save).await;
        store.flush().await.unwrap();

        let bodies = got.lock().unwrap().clone();
        let spans: Vec<&Value> = bodies
            .iter()
            .flat_map(|b| {
                b["resourceSpans"][0]["scopeSpans"][0]["spans"]
                    .as_array()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            spans.len(),
            2,
            "the top-level workflow span is the run's own"
        );
        let (root, charge) = (spans[0], spans[1]);
        assert_eq!(root["traceId"], "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(root["parentSpanId"], "00f067aa0ba902b7");
        assert_eq!(charge["traceId"], root["traceId"]);
        assert_eq!(charge["parentSpanId"], root["spanId"]);
        assert_eq!(charge["name"], "charge");
        assert_eq!(root["kind"], 2, "an execution is a SERVER span (a request)");
        assert_eq!(charge["kind"], 1);
        assert_eq!(charge["startTimeUnixNano"], "997000000");
        let seg = TraceContext::for_segment(incoming, "run_a", 991);
        assert_eq!(root["spanId"], format!("{:016x}", seg.span_id));
        assert_eq!(
            inner.0.lock().unwrap().len(),
            3,
            "every save still reaches the run history"
        );
        assert_eq!(store.stats().exported.load(Ordering::Relaxed), 2);
    }

    /// CORE-2: at a ratio of 0 a run that went well is not exported, and one that failed, or
    /// needed a second attempt at a step, leaves whole.
    #[tokio::test]
    async fn sampling_always_keeps_failed_and_retried_runs() {
        let (endpoint, got) = collector().await;
        let inner = Arc::new(Memory::default()) as Arc<dyn TraceStore>;
        let none = TraceSampling::from_names(Some("traceidratio"), Some("0")).unwrap();
        let store = OtlpTraceStore::spawn(inner, "gw", &endpoint, none).unwrap();
        for (run_id, ok, attempts) in [("good", true, 1), ("bad", false, 1), ("again", true, 2)] {
            let run = TraceRun {
                run_id: run_id.to_owned(),
                workflow_id: run_id.to_owned(),
                ok,
                error_code: (!ok).then(|| "card_declined".to_owned()),
                duration_ms: 1.0,
                started_at_ms: 5,
                trace_id: None,
                parent_span_id: None,
                facts: blok_engine::RunFacts::default(),
            };
            store.save_run(&run).await.unwrap();
            for name in ["first", "second"] {
                let mut span = step(run_id, UnitKind::Node, "n/x@1", Some("w"), Some(name));
                span.span.attempts = if name == "second" { attempts } else { 1 };
                store.save_span(&span).await.unwrap();
            }
        }
        store.flush().await.unwrap();
        let bodies = got.lock().unwrap().clone();
        let names: Vec<&str> = bodies
            .iter()
            .flat_map(|b| {
                b["resourceSpans"][0]["scopeSpans"][0]["spans"]
                    .as_array()
                    .unwrap()
            })
            .map(|span| span["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["bad", "first", "second", "again", "first", "second"]
        );
    }

    #[test]
    fn the_ratio_is_kept_and_a_sampled_caller_wins() {
        let ratio = |arg| TraceSampling::from_names(Some("parentbased_traceidratio"), Some(arg));
        let run = |id: String| TraceRun {
            run_id: id,
            workflow_id: "w".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 1.0,
            started_at_ms: 5,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        let tenth = ratio("0.1").unwrap();
        let kept = (0..10_000)
            .filter(|i| tenth.keeps(&run(format!("run_{i}")), None))
            .count();
        assert!((850..1_150).contains(&kept), "{kept} of 10000");
        let caller = TraceContext::parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        let off = TraceSampling::from_names(Some("always_off"), None).unwrap();
        assert!(off.keeps(&run("r".to_owned()), caller));
        assert_eq!(
            TraceSampling::from_names(None, None),
            Ok(TraceSampling::ALL)
        );
        for bad in ["1.5", "-1", "NaN", "ten"] {
            assert!(ratio(bad).is_err(), "{bad}");
        }
        assert!(TraceSampling::from_names(Some("jaeger_remote"), None).is_err());
    }

    /// ADR 0035: a step inside a sub-workflow is a child of that call's span, and two calls of
    /// the same workflow keep their steps apart.
    #[test]
    fn a_sub_workflow_step_nests_under_its_call() {
        let at = |kind, id: &str, key: &str, path: &str, within: Option<&str>| {
            let mut saved = step("run_n", kind, id, Some("w"), Some(key));
            saved.span.path = Some(path.to_owned());
            saved.span.within = within.map(str::to_owned);
            let mut out = String::new();
            write_step(&mut out, &saved, (7, Some(42)));
            serde_json::from_str::<Value>(&out).unwrap()
        };
        let first = at(UnitKind::Workflow, "workflows/child@1", "a", "a", None);
        let second = at(UnitKind::Workflow, "workflows/child@1", "b", "b", None);
        let inner_a = at(UnitKind::Node, "n/x@1", "inner", "a:inner", Some("a"));
        let inner_b = at(UnitKind::Node, "n/x@1", "inner", "b:inner", Some("b"));
        assert_eq!(first["parentSpanId"], format!("{:016x}", 42));
        assert_eq!(inner_a["parentSpanId"], first["spanId"]);
        assert_eq!(inner_b["parentSpanId"], second["spanId"]);
        assert_ne!(first["spanId"], second["spanId"]);
    }

    /// The cost fix of ADR 0031: rows saved within a window leave in one POST, not one per row.
    #[tokio::test]
    async fn rows_saved_within_a_window_leave_in_one_post() {
        let (endpoint, got) = collector().await;
        let inner = Arc::new(Memory::default()) as Arc<dyn TraceStore>;
        let store = OtlpTraceStore::spawn(inner, "gw", &endpoint, TraceSampling::ALL).unwrap();
        for i in 0..3 {
            let span = step("run_c", UnitKind::Node, "psp/charge@1", Some("pay"), None);
            store.save_span(&span).await.unwrap();
            assert!(
                got.lock().unwrap().is_empty(),
                "row {i} was sent on its own"
            );
        }
        tokio::time::sleep(BATCH_WINDOW + Duration::from_millis(500)).await;
        let bodies = got.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1);
        let spans = &bodies[0]["resourceSpans"][0]["scopeSpans"][0]["spans"];
        assert_eq!(spans.as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_run_without_incoming_context_gets_its_own_trace_and_a_failure_status() {
        let run = TraceRun {
            run_id: "run_b".to_owned(),
            workflow_id: "pay".to_owned(),
            ok: false,
            error_code: Some("card_declined".to_owned()),
            duration_ms: 1.0,
            started_at_ms: 5,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        let span = run_json(&run);
        assert_eq!(span["traceId"], format!("{:032x}", run_trace_id("run_b")));
        assert_eq!(span["parentSpanId"], "");
        assert_eq!(span["status"]["code"], 2);
        assert_eq!(span["status"]["message"], "card_declined");
        let waiting = TraceRun {
            error_code: Some(CODE_WORKFLOW_SUSPENDED.to_owned()),
            ..run.clone()
        };
        assert_eq!(run_json(&waiting)["status"]["code"], 0);
        let odd = TraceRun {
            workflow_id: "pay \"eu\"\\\n\u{1}ção".to_owned(),
            ..run
        };
        assert_eq!(run_json(&odd)["name"], odd.workflow_id, "escaped as JSON");
        assert_eq!(
            run_json(&odd)["kind"],
            2,
            "SERVER without an incoming trace too"
        );
    }

    fn run_json(run: &TraceRun) -> Value {
        let mut out = String::new();
        write_run(&mut out, run, None);
        serde_json::from_str(&out).unwrap()
    }
}
