//! Per-run trace capture: correlates every `Span` emitted during one top-level call with a
//! single `run_id` and persists it through the optional `TraceStore` port (Studio / Blok Cloud).
//!
//! Uses a Tokio task-local collector, so the domain `Span` stays transport-agnostic and
//! concurrent requests never mix their spans.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use blok_domain::{BlokError, Span};

use crate::ports::{Clock, Logger, SpanSink, TraceRun, TraceSpan, TraceStore};
use crate::telling::Measure;

type Collector = Arc<Mutex<Vec<(Span, u64)>>>;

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
        let _ = RUN_COLLECTOR.try_with(|c| {
            if let Ok(mut guard) = c.lock() {
                guard.push((span.clone(), now));
            }
        });
        self.inner.record(span);
    }

    fn measure(&self, measure: Measure) -> Option<String> {
        self.inner.measure(measure)
    }
}

/// Returns `true` when already executing inside a traced top-level run.
pub(crate) fn inside_traced_run() -> bool {
    RUN_COLLECTOR.try_with(|_| ()).is_ok()
}

/// Generates a unique, sortable, multi-replica-safe run id when the caller supplied none.
pub(crate) fn next_run_id(now_ms: u64) -> String {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let salt = crate::freeze().salt() & 0xffff_ffff;
    format!("run_{now_ms}_{salt:08x}_{seq}")
}

/// A name for one engine, unique across processes and engines, as the owner of the runs it holds.
pub(crate) fn next_worker_id() -> String {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("engine-{}-{}-{seq}", *INSTANCE_SALT, std::process::id())
}

/// Executes `fut` inside a fresh collector scope and returns its output plus collected spans.
pub(crate) async fn collect_spans<F, T>(fut: F) -> (T, Vec<(Span, u64)>)
where
    F: std::future::Future<Output = T>,
{
    let collector: Collector = Arc::new(Mutex::new(Vec::new()));
    let out = RUN_COLLECTOR.scope(Arc::clone(&collector), fut).await;
    let spans = collector
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    (out, spans)
}

/// Persists one finished run and its spans; storage failures are logged, never propagated.
/// `whole`: the run was never journaled, so no other execution adds to its trace.
pub(crate) async fn persist_run(
    store: &dyn TraceStore,
    log: &dyn Logger,
    run: TraceRun,
    spans: Vec<(Span, u64)>,
    whole: bool,
) {
    let spans = spans
        .into_iter()
        .map(|(span, recorded_at_ms)| TraceSpan {
            run_id: run.run_id.clone(),
            span,
            recorded_at_ms,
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
