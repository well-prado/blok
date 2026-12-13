//! The runtime side of `blokctl obs` (ADR 0031): turns `blok.json`'s observability modules into
//! the sinks, decorators, scrape-time collectors and routes `blokctl serve` and `dev` mount.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use blok_engine::{Logger, SpanSink, SqlGateway, TraceStore};
use blok_server::metrics::{Collector, Family};
use blok_server::otlp::OtlpStats;
use blok_server::{
    JsonLogger, MeteredSqlGateway, OtlpTraceStore, PrometheusMetricsRegistry, Readiness,
    ReadyCheck, observe_request, ready_router,
};
use blok_store_sql::SqlStore;
use blok_triggers::polyglot::PolyglotWorkers;

use crate::project::BlokProjectConfig;

/// What a server mounts for the project's observability modules.
pub struct Observability {
    service: String,
    /// `GET /metrics` and its registry (`metrics` module).
    pub metrics: Option<Arc<PrometheusMetricsRegistry>>,
    /// Where the engine records each step's span.
    pub span_sink: Option<Arc<dyn SpanSink>>,
    /// JSON lines on stderr, always on: without it a 500 leaves no trace in the server's output.
    pub logger: Arc<dyn Logger>,
    otlp_endpoint: Option<String>,
    readiness: Readiness,
}

impl std::fmt::Debug for Observability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Observability")
            .field("metrics", &self.metrics.is_some())
            .field("otlp_endpoint", &self.otlp_endpoint)
            .field("readiness", &self.readiness)
            .finish_non_exhaustive()
    }
}

impl Observability {
    pub fn from_project(project: &BlokProjectConfig) -> Self {
        let metrics = project
            .observability
            .has("metrics")
            .then(|| Arc::new(PrometheusMetricsRegistry::new(&project.name)));
        let otlp_endpoint = project
            .observability
            .has("tracing")
            .then(|| {
                std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| project.observability.otlp_endpoint.clone())
            })
            .flatten();
        Self {
            service: project.name.clone(),
            span_sink: metrics.clone().map(|m| m as Arc<dyn SpanSink>),
            metrics,
            logger: Arc::new(JsonLogger::new(&project.name)),
            otlp_endpoint,
            readiness: Readiness::default(),
        }
    }

    /// The run history, every run of it also exported as an OTLP trace (`tracing` module).
    pub fn trace_store(&self, inner: Arc<dyn TraceStore>) -> Arc<dyn TraceStore> {
        let Some(endpoint) = &self.otlp_endpoint else {
            return inner;
        };
        if tokio::runtime::Handle::try_current().is_err() {
            return inner;
        }
        match OtlpTraceStore::spawn(Arc::clone(&inner), &self.service, endpoint) {
            Ok(store) => {
                self.collect(otlp_collector(store.stats(), self.service.clone()));
                Arc::new(store)
            }
            Err(err) => {
                eprintln!("[blok] OTLP export off: {}", err.message);
                inner
            }
        }
    }

    /// The project database lent to nodes, timed into `blok_sql_duration_ms` (`metrics` module).
    pub fn sql_gateway(&self, inner: Arc<dyn SqlGateway>) -> Arc<dyn SqlGateway> {
        match &self.metrics {
            Some(metrics) => Arc::new(MeteredSqlGateway::new(inner, Arc::clone(metrics))),
            None => inner,
        }
    }

    /// `/ready` pings `store`; `/metrics` reads its unfinished runs, trace writer and pool.
    pub fn watch_database(&self, store: &Arc<SqlStore>) {
        let ping = Arc::clone(store);
        let check: ReadyCheck = Arc::new(move || {
            let store = Arc::clone(&ping);
            Box::pin(async move { store.ping().await.map_err(|e| e.message) })
        });
        self.readiness.set("database", check);
        self.collect(store_collector(Arc::clone(store), self.service.clone()));
    }

    /// `/ready` requires a live worker for every polyglot language the project uses.
    pub fn watch_workers(&self, workers: &Arc<PolyglotWorkers>) {
        let workers = Arc::clone(workers);
        let check: ReadyCheck = Arc::new(move || {
            let workers = Arc::clone(&workers);
            Box::pin(async move {
                // Its own task: a probe that times out must not cancel a worker booting.
                let warm = tokio::spawn(async move {
                    for lang in workers.languages() {
                        workers
                            .warm(lang)
                            .await
                            .map_err(|e| format!("{} worker: {}", lang.runtime_id(), e.message))?;
                    }
                    Ok(())
                });
                warm.await.map_err(|e| e.to_string())?
            })
        });
        self.readiness.set("workers", check);
    }

    /// The `/ready` checks; a graceful shutdown calls `drain()` on it first.
    pub fn readiness(&self) -> Readiness {
        self.readiness.clone()
    }

    /// `GET /ready` on `readiness`, and the middleware that keeps each request's `traceparent` for
    /// its run's logs and trace and counts it in flight.
    pub fn mount(router: Router, readiness: Readiness) -> Router {
        router
            .merge(ready_router(readiness))
            .layer(axum::middleware::from_fn(observe_request))
    }

    fn collect(&self, collector: Collector) {
        if let Some(metrics) = &self.metrics {
            metrics.add_collector(collector);
        }
    }
}

fn now_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::cast_precision_loss)]
fn seconds_since(now_ms: u64, then_ms: u64) -> f64 {
    now_ms.saturating_sub(then_ms) as f64 / 1000.0
}

fn otlp_collector(stats: Arc<OtlpStats>, service: String) -> Collector {
    Arc::new(move || {
        let (stats, service) = (Arc::clone(&stats), service.clone());
        Box::pin(async move {
            use std::sync::atomic::Ordering::Relaxed;
            let mut out = String::new();
            for (name, help, value) in [
                (
                    "blok_otlp_spans_exported_total",
                    "Spans the OTLP collector accepted.",
                    &stats.exported,
                ),
                (
                    "blok_otlp_spans_dropped_total",
                    "Spans dropped because the export queue was full.",
                    &stats.dropped,
                ),
                (
                    "blok_otlp_spans_failed_total",
                    "Spans in batches the OTLP collector refused or never got.",
                    &stats.failed,
                ),
            ] {
                #[allow(clippy::cast_precision_loss)]
                let value = value.load(Relaxed) as f64;
                Family::new(&mut out, &service, name, "counter", help).sample(&[], value);
            }
            out
        })
    })
}

fn store_collector(store: Arc<SqlStore>, service: String) -> Collector {
    Arc::new(move || {
        let (store, service) = (Arc::clone(&store), service.clone());
        Box::pin(async move {
            let mut out = String::new();
            write_trace_writer(&mut out, &service, &store);
            write_pool(&mut out, &service, &store);
            let now = now_ms();
            let gauges = store.run_gauges(now).await;
            Family::new(
                &mut out,
                &service,
                "blok_journal_up",
                "gauge",
                "1 when the durable journal answered this scrape.",
            )
            .sample(&[], if gauges.is_ok() { 1.0 } else { 0.0 });
            if let Ok(gauges) = gauges {
                let rows: Vec<RunRow<'_>> = gauges
                    .iter()
                    .map(|g| RunRow {
                        labels: [
                            ("workflow", g.workflow_id.as_str()),
                            ("status", g.status.as_str()),
                        ],
                        count: g.count,
                        due: g.due,
                        orphaned: g.orphaned,
                        retrying: g.retrying,
                        oldest_ms: g.oldest_created_at_ms,
                        oldest_due_ms: g.oldest_due_at_ms,
                    })
                    .collect();
                write_runs(&mut out, &service, now, &rows);
            }
            out
        })
    })
}

#[allow(clippy::cast_precision_loss)]
fn write_trace_writer(out: &mut String, service: &str, store: &SqlStore) {
    let stats = store.trace_writer_stats();
    Family::new(
        out,
        service,
        "blok_trace_writer_queued",
        "gauge",
        "Run-history rows waiting for the background writer.",
    )
    .sample(&[], stats.queued as f64);
    for (name, help, value) in [
        (
            "blok_trace_writer_rows_written_total",
            "Run-history rows written.",
            stats.written_total,
        ),
        (
            "blok_trace_writer_rows_dropped_total",
            "Run-history rows dropped because the writer's queue was full.",
            stats.dropped_total,
        ),
        (
            "blok_trace_writer_rows_failed_total",
            "Run-history rows lost with a write that failed.",
            stats.failed_total,
        ),
    ] {
        Family::new(out, service, name, "counter", help).sample(&[], value as f64);
    }
}

fn write_pool(out: &mut String, service: &str, store: &SqlStore) {
    let Some(pool) = store.pool_stats() else {
        return;
    };
    Family::new(
        out,
        service,
        "blok_db_pool_connections",
        "gauge",
        "Postgres pool connections by state.",
    )
    .sample(&[("state", "idle")], f64::from(pool.idle))
    .sample(
        &[("state", "busy")],
        f64::from(pool.size.saturating_sub(pool.idle)),
    );
    Family::new(
        out,
        service,
        "blok_db_pool_max_connections",
        "gauge",
        "Most connections the Postgres pool may open.",
    )
    .sample(&[], f64::from(pool.max));
}

/// A family of the durable-run gauges: name, help, and its value in one row.
type RunFamily<T> = (&'static str, &'static str, fn(&RunRow<'_>) -> T);

/// One `SqlStore::run_gauges` row, by workflow and status.
struct RunRow<'a> {
    labels: [(&'static str, &'a str); 2],
    count: u64,
    due: u64,
    orphaned: u64,
    retrying: u64,
    oldest_ms: Option<u64>,
    oldest_due_ms: Option<u64>,
}

#[allow(clippy::cast_precision_loss)]
fn write_runs(out: &mut String, service: &str, now: u64, rows: &[RunRow<'_>]) {
    let counts: [RunFamily<u64>; 4] = [
        ("blok_durable_runs", "Unfinished durable runs.", |r| r.count),
        (
            "blok_durable_runs_due",
            "Durable runs claimable now: due and held by no live process.",
            |r| r.due,
        ),
        (
            "blok_durable_runs_orphaned",
            "Durable runs whose holder stopped renewing its lease.",
            |r| r.orphaned,
        ),
        (
            "blok_durable_runs_retrying",
            "Durable runs past their first attempt.",
            |r| r.retrying,
        ),
    ];
    for (name, help, value) in counts {
        let mut family = Family::new(out, service, name, "gauge", help);
        for row in rows {
            family.sample(&row.labels, value(row) as f64);
        }
    }
    let ages: [RunFamily<Option<u64>>; 2] = [
        (
            "blok_durable_run_oldest_age_seconds",
            "Age of the oldest unfinished durable run.",
            |r| r.oldest_ms,
        ),
        (
            "blok_durable_run_due_lag_seconds",
            "How long the oldest due durable run has waited to be claimed.",
            |r| r.oldest_due_ms,
        ),
    ];
    for (name, help, at) in ages {
        let mut family = Family::new(out, service, name, "gauge", help);
        for row in rows {
            if let Some(at) = at(row) {
                family.sample(&row.labels, seconds_since(now, at));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(modules: &[&str]) -> BlokProjectConfig {
        serde_json::from_value(serde_json::json!({
            "name": "gw",
            "version": "1.0.0",
            "observability": { "modules": modules },
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn metrics_read_the_database_at_scrape_and_ready_pings_it() {
        let obs = Observability::from_project(&project(&["metrics"]));
        let db = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let run: blok_engine::RunRecord = serde_json::from_value(serde_json::json!({
            "runId": "r1", "workflowId": "pay", "status": "waiting", "input": {},
            "output": null, "error": null, "wakeupStepKey": null, "wakeupAtMs": 2000,
            "createdAtMs": 1000, "updatedAtMs": 1000, "attempt": 1, "nextAtMs": 2000,
        }))
        .unwrap();
        blok_engine::RunJournal::start_run(db.as_ref(), &run)
            .await
            .unwrap();
        obs.watch_database(&db);
        let text = obs.metrics.as_ref().unwrap().render().await;
        for line in [
            "blok_journal_up{service=\"gw\"} 1",
            "blok_trace_writer_queued{service=\"gw\"} 0",
            "blok_durable_runs{service=\"gw\",workflow=\"pay\",status=\"waiting\"} 1",
            "blok_durable_runs_due{service=\"gw\",workflow=\"pay\",status=\"waiting\"} 1",
            "blok_durable_run_due_lag_seconds{service=\"gw\",workflow=\"pay\",status=\"waiting\"}",
        ] {
            assert!(text.contains(line), "missing {line} in\n{text}");
        }
        let (ready, body) = obs.readiness().evaluate().await;
        assert!(ready, "{body}");
    }

    #[test]
    fn no_module_no_metrics_and_untouched_decorators() {
        let obs = Observability::from_project(&project(&[]));
        assert!(obs.metrics.is_none() && obs.span_sink.is_none());
        assert!(obs.otlp_endpoint.is_none());
    }
}
