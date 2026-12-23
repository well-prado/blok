//! Per-run trace capture: correlates every `Span` emitted during one top-level call with a
//! single `run_id` and persists it through the optional `TraceStore` port (Studio / Blok Cloud).
//!
//! Uses a Tokio task-local collector, so the domain `Span` stays transport-agnostic and
//! concurrent requests never mix their spans.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use blok_domain::Span;

use crate::ports::{Clock, Logger, SpanSink, TraceRun, TraceSpan, TraceStore};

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
pub(crate) async fn persist_run(
    store: &dyn TraceStore,
    log: &dyn Logger,
    run: TraceRun,
    spans: Vec<(Span, u64)>,
) {
    if let Err(err) = store.save_run(&run).await {
        log.error(&format!("trace save_run failed: {}", err.message));
        return;
    }
    for (span, recorded_at_ms) in spans {
        let rec = TraceSpan {
            run_id: run.run_id.clone(),
            span,
            recorded_at_ms,
        };
        if let Err(err) = store.save_span(&rec).await {
            log.error(&format!("trace save_span failed: {}", err.message));
        }
    }
}
