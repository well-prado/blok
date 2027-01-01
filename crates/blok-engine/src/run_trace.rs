//! Per-run trace capture: correlates every `Span` emitted during one top-level call with a
//! single `run_id` and persists it through the optional `TraceStore` port (Studio / Blok Cloud).
//!
//! Uses a Tokio task-local collector, so the domain `Span` stays transport-agnostic and
//! concurrent requests never mix their spans.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use blok_domain::never_store::json_bytes;
use blok_domain::{BlokError, Span};
use serde_json::Value;

use crate::engine::Given;
use crate::kept_values::{Gathered, Keeping, StepValues};
use crate::ports::{Clock, Logger, SpanSink, TraceRun, TraceSpan, TraceStore};
use crate::telling::Measure;

/// A span, when it was recorded, and what is kept of its values.
pub(crate) type Recorded = (Span, u64, Option<Box<StepValues>>);

/// What one execution of a run leaves behind.
#[derive(Default)]
pub(crate) struct Collected {
    spans: Vec<Recorded>,
    values: Option<Gathered>,
    /// Somebody is trying the workflow out: no metric hears of it.
    trial: bool,
}

type Collector = Arc<Mutex<Collected>>;

tokio::task_local! {
    static RUN_COLLECTOR: Collector;
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);
static INSTANCE_SALT: LazyLock<String> = LazyLock::new(|| {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!("{:08x}", hasher.finish() & 0xffff_ffff)
});

/// `SpanSink` decorator forwarding to the user sink AND to the current run collector (if any).
pub(crate) struct RunTraceSink {
    inner: Arc<dyn SpanSink>,
    clock: Arc<dyn Clock>,
}

impl RunTraceSink {
    pub(crate) fn new(inner: Arc<dyn SpanSink>, clock: Arc<dyn Clock>) -> Self {
        Self { inner, clock }
    }
}

impl SpanSink for RunTraceSink {
    fn record(&self, span: Span) {
        let now = self.clock.now_ms();
        let trial = RUN_COLLECTOR.try_with(|c| {
            c.lock().is_ok_and(|mut guard| {
                guard.spans.push((span.clone(), now, None));
                guard.trial
            })
        });
        if !trial.unwrap_or_default() {
            self.inner.record(span);
        }
    }

    fn measure(&self, measure: Measure) -> Option<String> {
        self.inner.measure(measure)
    }
}

/// Returns `true` when already executing inside a traced top-level run.
pub(crate) fn inside_traced_run() -> bool {
    RUN_COLLECTOR.try_with(|_| ()).is_ok()
}

/// Generates a unique, sortable, multi-replica-safe run id when the caller supplied none:
/// the ids of one process sort as they were made, those of one millisecond too.
pub(crate) fn next_run_id(now_ms: u64) -> String {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let salt = crate::freeze().salt() & 0xffff_ffff;
    format!("run_{now_ms}_{salt:08x}_{seq:010}")
}

/// A text no other call returns, in any process: a name for something that has no key of its own.
#[must_use]
pub fn fresh_id(now_ms: u64) -> String {
    next_run_id(now_ms)
}

/// A name for one engine, unique across processes and engines, as the owner of the runs it holds.
pub(crate) fn next_worker_id() -> String {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("engine-{}-{}-{seq}", *INSTANCE_SALT, std::process::id())
}

/// Runs `with` on the values the run being traced gathers, if it keeps any.
fn gathering<T>(with: impl FnOnce(&mut Gathered) -> T) -> Option<T> {
    RUN_COLLECTOR
        .try_with(|c| c.lock().ok()?.values.as_mut().map(with))
        .ok()
        .flatten()
}

/// Keeps a step's input, taken before the step runs; `None` when this run keeps no values. Of a
/// step with `neverStore` (`never`) only the size is kept, whatever the app keeps of others.
pub(crate) fn keep_input(input: &Value, never: bool) -> Option<Box<StepValues>> {
    if never {
        return only_size(input);
    }
    gathering(|values| Box::new(values.input(input)))
}

/// Keeps the request of a run.
pub(crate) fn keep_request(input: &Value, never: bool) -> Option<Box<StepValues>> {
    if never {
        return only_size(input);
    }
    gathering(|values| Box::new(values.request(input)))
}

fn only_size(input: &Value) -> Option<Box<StepValues>> {
    learn_secrets(input);
    inside_traced_run().then(|| Box::new(StepValues::of_size(input)))
}

/// Learns the secrets of a value a run read, so no later value shows them.
pub(crate) fn learn_secrets(value: &Value) {
    let _ = gathering(|values| values.learn(value));
}

/// `text` without the secrets the run read so far, when it keeps values.
pub(crate) fn without_secrets(text: &str) -> String {
    gathering(|values| values.hide(text)).unwrap_or_else(|| text.to_owned())
}

/// Puts how a call ended beside its input, on the span just recorded for it.
pub(crate) fn keep_ended(kept: Option<Box<StepValues>>, ended: Result<&Value, &BlokError>) {
    let Some(mut kept) = kept else { return };
    if let Some(sizes) = &mut kept.not_stored {
        sizes.output = ended.ok().map(json_bytes);
    } else {
        let _ = gathering(|values| values.ended(&mut kept, ended));
    }
    let _ = RUN_COLLECTOR.try_with(|c| {
        if let Ok(mut guard) = c.lock()
            && let Some(last) = guard.spans.last_mut()
        {
            last.2 = Some(kept);
        }
    });
}

/// Keeps an output nobody called a node for, on the span just recorded for its step.
pub(crate) fn keep_given(given: Given, output: &Value) {
    let kept = gathering(|_| {
        Box::new(StepValues {
            given: Some(given),
            ..StepValues::default()
        })
    });
    keep_ended(kept, Ok(output));
}

/// Executes `fut` inside a fresh collector scope and returns its output plus collected spans.
pub(crate) async fn collect_spans<F, T>(keeping: &Keeping, trial: bool, fut: F) -> (T, Collected)
where
    F: std::future::Future<Output = T>,
{
    let collector: Collector = Arc::new(Mutex::new(Collected {
        spans: Vec::new(),
        values: Gathered::new(keeping),
        trial,
    }));
    let out = RUN_COLLECTOR.scope(Arc::clone(&collector), fut).await;
    let collected = collector
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    (out, collected)
}

/// Persists one finished run and its spans; storage failures are logged, never propagated.
/// `whole`: the run was never journaled, so no other execution adds to its trace.
pub(crate) async fn persist_run(
    store: &dyn TraceStore,
    log: &dyn Logger,
    run: TraceRun,
    collected: Collected,
    whole: bool,
) {
    let Collected { spans, values, .. } = collected;
    let values = values.filter(|values| values.wants(run.error_code.as_deref()));
    let spans = spans
        .into_iter()
        .map(|(span, recorded_at_ms, kept)| TraceSpan {
            run_id: run.run_id.clone(),
            span,
            recorded_at_ms,
            values: kept.and_then(|mut kept| {
                if kept.not_stored.is_some() {
                    return Some(kept);
                }
                values.as_ref()?.scrub(&mut kept);
                Some(kept)
            }),
        })
        .collect();
    let saved = if whole {
        store.save_whole_run(run, spans).await
    } else {
        save_apart(store, &run, &spans).await
    };
    if let Err(err) = saved {
        log.error(&format!("trace save failed: {}", err.message));
    }
}

/// Saves a run, then each of its spans; a span that fails does not stop the ones after it.
pub(crate) async fn save_apart<S: TraceStore + ?Sized>(
    store: &S,
    run: &TraceRun,
    spans: &[TraceSpan],
) -> Result<(), BlokError> {
    store.save_run(run).await?;
    let mut saved = Ok(());
    for span in spans {
        saved = saved.and(store.save_span(span).await);
    }
    saved
}
