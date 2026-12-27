//! The runtime side of `blokctl obs` (ADR 0031): turns `blok.json`'s observability modules into
//! the sinks, decorators, scrape-time collectors and routes `blokctl serve` and `dev` mount.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use blok_alerting::AlertStore;
use blok_domain::{BlokError, NodeContract};
use blok_engine::{Logger, SpanSink, SqlGateway, TraceStore, rest};
use blok_server::metrics::{Collector, Family};
use blok_server::otlp::{OtlpStats, TraceSampling};
use blok_server::studio_api::observability::{Backends, LogsBackend, MetricsBackend};
use blok_server::{
    JsonLogger, MeteredSqlGateway, OtlpTraceStore, PrometheusMetricsRegistry, Readiness,
    ReadyCheck, around, observe_request, with_ready,
};
use blok_store_sql::{RunGauge, SqlStore};
use blok_triggers::polyglot::PolyglotWorkers;
use blok_triggers::{LocalWorkerPool, WorkerLaunch, set_worker_output_sink};

use super::app_metrics;
use super::backend::{LogBackend, MetricStore, data_dir};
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
    /// A line for each request answered with 4xx or 5xx (`logging` module).
    pub log_refusals: bool,
    otlp_endpoint: Option<String>,
    sampling: TraceSampling,
    readiness: Readiness,
    /// The series the app keeps (`obs add metrics --backend blok`).
    metric_store: Option<Arc<MetricStore>>,
    /// The log lines the app keeps (`obs add logging --backend blok`).
    log_store: Option<Arc<LogBackend>>,
}

/// The stores the app keeps, shared with Studio's API and the alert loop.
#[derive(Debug, Clone, Default)]
pub struct Stores {
    pub metrics: Option<Arc<MetricStore>>,
    pub logs: Option<Arc<LogBackend>>,
}

impl Stores {
    /// Whether this process keeps something that Studio reads.
    pub fn any(&self) -> bool {
        self.metrics.is_some() || self.logs.is_some()
    }

    /// What Studio's API reads; `alerts` when BLOK evaluates the project's rules.
    pub fn backends(&self, alerts: Option<Arc<dyn AlertStore>>) -> Backends {
        Backends {
            metrics: self.metrics.clone().map(|m| m as Arc<dyn MetricsBackend>),
            runs: None,
            logs: self.logs.clone().map(|l| l as Arc<dyn LogsBackend>),
            alerts,
        }
    }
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
    /// With `prints_plain` (`blokctl dev`) what a handler prints reaches stderr as it is. `port`
    /// tells this process from another of the same machine.
    pub fn from_project(
        project: &BlokProjectConfig,
        project_dir: &Path,
        port: Option<u16>,
        prints_plain: bool,
    ) -> Self {
        Self::from_env(project, project_dir, port, prints_plain, |name| {
            std::env::var(name).ok()
        })
    }

    /// `from_project` with the process environment given: `BLOK_OBSERVABILITY` (`metrics,tracing`)
    /// turns modules on besides `blok.json`'s, so a platform (BLOK Cloud) can trace every app it
    /// runs; `OTEL_SERVICE_NAME` names the service in traces and logs (default: the project).
    pub(crate) fn from_env(
        project: &BlokProjectConfig,
        project_dir: &Path,
        port: Option<u16>,
        prints_plain: bool,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let platform = set("BLOK_OBSERVABILITY").unwrap_or_default();
        let on = |module: &str| {
            project.observability.has(module) || platform.split(',').any(|m| m.trim() == module)
        };
        let service = set("OTEL_SERVICE_NAME").unwrap_or_else(|| project.name.clone());
        let metrics =
            on("metrics").then(|| Arc::new(PrometheusMetricsRegistry::new(&project.name)));
        let otlp_endpoint = on("tracing")
            .then(|| {
                set("OTEL_EXPORTER_OTLP_ENDPOINT")
                    .or_else(|| project.observability.otlp_endpoint.clone())
            })
            .flatten();
        let data = data_dir(project_dir, set("BLOK_OBSERVABILITY_DIR"));
        let config = &project.observability;
        let metric_store = config
            .keeps_metrics()
            .then(|| Arc::new(MetricStore::new(data.clone(), &service, port)));
        let log_store = config
            .keeps_logs()
            .then(|| Arc::new(LogBackend::new(data, &service)));
        let mut logger = JsonLogger::new(&service).prints_plain(prints_plain);
        if let Some(store) = log_store.clone() {
            logger = logger.tee(Arc::new(move |line| store.push(line, None)));
        }
        let sampling = TraceSampling::from_names(
            set("OTEL_TRACES_SAMPLER").as_deref(),
            set("OTEL_TRACES_SAMPLER_ARG").as_deref(),
        )
        .unwrap_or_else(|why| {
            eprintln!("[blok] {why}: exporting every run");
            TraceSampling::ALL
        });
        Self {
            span_sink: metrics.clone().map(|m| m as Arc<dyn SpanSink>),
            metrics,
            logger: Arc::new(logger),
            log_refusals: on("logging"),
            service,
            otlp_endpoint,
            sampling,
            readiness: Readiness::default(),
            metric_store,
            log_store,
        }
    }

    /// Opens the stores the app keeps and starts filling them; a no-op with neither.
    pub fn start_stores(&self) {
        if let (Some(store), Some(registry)) = (&self.metric_store, &self.metrics) {
            store.start(Arc::clone(registry));
        }
        if let Some(store) = &self.log_store {
            store.start();
            let sink = Arc::clone(store);
            set_worker_output_sink(Some(Arc::new(move |runtime, line| {
                sink.push(line.to_owned(), Some(runtime));
            })));
        }
    }

    /// Writes what the stores still hold in memory and gives their folder up.
    pub async fn close_stores(stores: Stores) {
        let closed = tokio::task::spawn_blocking(move || {
            if let Some(metrics) = stores.metrics {
                metrics.close();
            }
            if let Some(logs) = stores.logs {
                set_worker_output_sink(None);
                logs.close();
            }
        });
        if let Err(err) = closed.await {
            eprintln!("[blok] closing the observability stores failed: {err}");
        }
    }

    pub fn stores(&self) -> Stores {
        Stores {
            metrics: self.metric_store.clone(),
            logs: self.log_store.clone(),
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
        match OtlpTraceStore::spawn(Arc::clone(&inner), &self.service, endpoint, self.sampling) {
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
            Box::pin(async move {
                // Asking would wake a database that sleeps, for as long as somebody probes.
                if rest().is_resting() {
                    return Ok(());
                }
                rest().looking(store.ping()).await.map_err(|e| e.message)
            })
        });
        self.readiness.set("database", check);
        self.collect(store_collector(Arc::clone(store), self.service.clone()));
    }

    /// `/metrics` runs the queries blok.json `observability.metrics` names, read-only on `db`.
    /// Read at boot, as the rest of `observability` is.
    pub fn watch_app_metrics(
        &self,
        project_dir: &std::path::Path,
        project: &BlokProjectConfig,
        db: &Arc<SqlStore>,
    ) -> Result<(), BlokError> {
        let metrics = &project.observability.metrics;
        let Some(registry) = self.metrics.as_ref().filter(|_| !metrics.is_empty()) else {
            return Ok(());
        };
        let queries = crate::project::load_queries(project_dir)?;
        let problems = app_metrics::problems(metrics, &queries);
        if !problems.is_empty() {
            return Err(BlokError::invalid_input(problems.join("\n"), "cli.obs"));
        }
        registry.reserve(metrics.iter().map(|metric| metric.name.as_str()));
        self.collect(app_metrics::collector(
            metrics,
            &queries,
            Arc::clone(db) as Arc<dyn SqlGateway>,
            Arc::clone(&self.logger),
            self.service.clone(),
        ));
        Ok(())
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

    /// `/ready` requires a live Node.js, Bun or Python worker for each of those runtimes the
    /// project's handlers use: a probe finding none starts one, and fails if it does not answer.
    pub fn watch_interpreters(
        &self,
        pool: &Arc<LocalWorkerPool>,
        launches: Vec<Arc<WorkerLaunch>>,
    ) {
        let pool = Arc::clone(pool);
        let check: ReadyCheck = Arc::new(move || {
            let (pool, launches) = (Arc::clone(&pool), launches.clone());
            Box::pin(async move {
                // Its own task: a probe that times out must not cancel a worker booting.
                let warm = tokio::spawn(async move {
                    for launch in &launches {
                        let worker = pool.worker_for(launch).await;
                        worker
                            .prewarm()
                            .await
                            .map_err(|e| format!("{} worker: {}", launch.runtime_id, e.message))?;
                    }
                    Ok(())
                });
                warm.await.map_err(|e| e.to_string())?
            })
        });
        self.readiness.set("interpreters", check);
    }

    /// `/metrics` exports each error the contracts declare at 0, so an alert on
    /// `increase(blok_node_errors_total[..])` sees the first one.
    pub fn declare_errors(&self, contracts: &[NodeContract]) {
        if let Some(metrics) = &self.metrics {
            metrics.declare_node_errors(
                contracts
                    .iter()
                    .flat_map(|c| c.errors.iter().map(|code| (c.id.as_str(), code.as_str()))),
            );
        }
    }

    /// The `/ready` checks; a graceful shutdown calls `drain()` on it first.
    pub fn readiness(&self) -> Readiness {
        self.readiness.clone()
    }

    /// `GET /ready` on `readiness`, and the middleware that keeps each request's `traceparent` for
    /// its run's logs and trace and counts it in flight.
    pub fn mount(router: Router, readiness: Readiness) -> Router {
        around(
            with_ready(router, readiness),
            axum::middleware::from_fn(observe_request),
        )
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
    let last: Arc<Mutex<Option<Vec<RunGauge>>>> = Arc::default();
    Arc::new(move || {
        let (store, service, last) = (Arc::clone(&store), service.clone(), Arc::clone(&last));
        Box::pin(async move {
            let mut out = String::new();
            write_trace_writer(&mut out, &service, &store);
            write_pool(&mut out, &service, &store);
            let now = now_ms();
            let gauges = run_gauges(&store, &last, now).await;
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

/// The unfinished runs, which stay as last read while the process leaves its database alone.
async fn run_gauges(
    store: &SqlStore,
    last: &Mutex<Option<Vec<RunGauge>>>,
    now: u64,
) -> Result<Vec<RunGauge>, BlokError> {
    let kept = last.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(gauges) = kept.filter(|_| rest().is_resting()) {
        return Ok(gauges);
    }
    let gauges = rest().looking(store.run_gauges(now)).await?;
    *last.lock().unwrap_or_else(PoisonError::into_inner) = Some(gauges.clone());
    Ok(gauges)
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
        (
            "blok_trace_writer_runs_left_out_total",
            "Successful runs without effects left out of the run history, past its share of a second.",
            stats.left_out_total,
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
    use std::collections::BTreeMap;
    use std::time::Duration;

    use async_trait::async_trait;
    use blok_domain::{BlokError, JsonSchema};
    use blok_engine::{
        BlockJournal, CallOptions, Engine, EngineBuilder, Fence, NodeContext, NodeHandler,
        RunJournal, SqlResult, SqlStatement, SqlTransaction,
    };
    use serde_json::{Value, json};

    use super::*;

    fn project(modules: &[&str]) -> BlokProjectConfig {
        serde_json::from_value(serde_json::json!({
            "name": "gw",
            "version": "1.0.0",
            "observability": { "modules": modules },
        }))
        .unwrap()
    }

    #[test]
    fn the_platform_turns_tracing_and_metrics_on_and_names_the_service() {
        let env = |name: &str| match name {
            "BLOK_OBSERVABILITY" => Some("metrics, tracing".to_owned()),
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://otel".to_owned()),
            "OTEL_SERVICE_NAME" => Some("shop-payments".to_owned()),
            _ => None,
        };
        let obs = Observability::from_env(&project(&[]), Path::new("."), None, false, env);
        assert!(obs.metrics.is_some());
        assert_eq!(obs.otlp_endpoint.as_deref(), Some("http://otel"));
        assert_eq!(obs.service, "shop-payments");
        let off = Observability::from_env(&project(&[]), Path::new("."), None, false, |_| None);
        assert!(off.metrics.is_none() && off.otlp_endpoint.is_none());
        assert_eq!(off.service, "gw");
    }

    #[tokio::test]
    async fn metrics_read_the_database_at_scrape_and_ready_pings_it() {
        let obs = Observability::from_project(&project(&["metrics"]), Path::new("."), None, false);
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

    /// A node that runs `input.statements` with `ctx.sql`, then, when `dies`, never answers: the
    /// process is killed right after the write.
    struct Write {
        contract: NodeContract,
        dies: bool,
    }

    #[async_trait]
    impl NodeHandler for Write {
        fn contract(&self) -> &NodeContract {
            &self.contract
        }

        async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
            let statements: Vec<SqlStatement> =
                serde_json::from_value(input["statements"].clone()).unwrap();
            ctx.sql.as_ref().unwrap().run(&statements).await?;
            if self.dies {
                std::future::pending::<()>().await;
            }
            Ok(json!({}))
        }
    }

    /// The store, killed right after a transaction commits. Like every decorator of the database,
    /// it forwards `store_addr`.
    struct DiesAfterCommit(Arc<SqlStore>);

    #[async_trait]
    impl SqlGateway for DiesAfterCommit {
        async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            self.0.run(statements).await
        }

        async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
            self.0.read(statements).await
        }

        async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
            Ok(Arc::new(DyingTx(self.0.begin().await?)))
        }

        fn store_addr(&self) -> *const () {
            self.0.store_addr()
        }
    }

    struct DyingTx(Arc<dyn SqlTransaction>);

    #[async_trait]
    impl SqlTransaction for DyingTx {
        async fn run(
            &self,
            sql: &[SqlStatement],
            read_only: bool,
        ) -> Result<Vec<SqlResult>, BlokError> {
            self.0.run(sql, read_only).await
        }

        async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
            self.0.commit(journal).await?;
            std::future::pending().await
        }

        async fn rollback(&self) -> Result<(), BlokError> {
            self.0.rollback().await
        }
    }

    fn statement(sql: &str) -> SqlStatement {
        serde_json::from_value(json!({ "sql": sql, "params": [] })).unwrap()
    }

    /// Accounts `a` (100) and `b` (0), and an engine wired as `assemble_server` wires it with
    /// every module on: the journal is the store, the database is `obs.sql_gateway` over it.
    async fn metered_engine(workflow: Value) -> (Observability, Arc<SqlStore>, Engine) {
        let all = ["metrics", "logging", "tracing", "alerting", "dashboards"];
        let obs = Observability::from_project(&project(&all), Path::new("."), None, false);
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let setup = [
            statement("CREATE TABLE acct (id TEXT PRIMARY KEY, balance BIGINT NOT NULL)"),
            statement("INSERT INTO acct (id, balance) VALUES ('a', 100), ('b', 0)"),
        ];
        store.run(&setup).await.unwrap();
        let mut builder = EngineBuilder::new()
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .sql(obs.sql_gateway(Arc::new(DiesAfterCommit(Arc::clone(&store)))))
            .workflow("workflows/pay@1", serde_json::from_value(workflow).unwrap());
        for (id, dies) in [("t/write@1", false), ("t/write-then-die@1", true)] {
            let props = BTreeMap::from([("statements".to_owned(), JsonSchema::kind("array"))]);
            let output = JsonSchema::object(BTreeMap::new(), vec![]).closed();
            let mut contract = NodeContract::new(id, JsonSchema::object(props, vec![]), output);
            contract.effects = vec!["db".to_owned()];
            builder = builder.node(Arc::new(Write { contract, dies }));
        }
        let engine = builder.build().map_err(|p| p.join("; ")).unwrap().0;
        (obs, store, engine)
    }

    fn write(name: &str, node: &str, sql: &str) -> Value {
        let statements = [json!({ "sql": sql, "params": [] })];
        json!({ "name": name, "node": node, "inputs": { "statements": statements } })
    }

    /// Runs `pay@1` as run `run` until the process "dies" (the call never answers).
    async fn killed(engine: &Engine, run: &str) {
        let options = CallOptions {
            run_id: Some(run.to_owned()),
            ..CallOptions::default()
        };
        let call = engine.call_with_options("workflows/pay@1", json!({}), options);
        let died = tokio::time::timeout(Duration::from_millis(500), call).await;
        assert!(died.is_err(), "the run answered: {died:?}");
    }

    async fn balances(store: &SqlStore) -> Vec<Value> {
        let read = [statement("SELECT balance FROM acct ORDER BY id")];
        let rows = store.run(&read).await.unwrap().remove(0).rows;
        rows.into_iter().map(|r| r["balance"].clone()).collect()
    }

    /// ADR 0027 §4: with `metrics` on the engine saw the timed gateway, not the journal's store,
    /// so a durable db step's `ctx.sql` writes committed before its journal row: a kill in between
    /// left the money moved and the step unjournaled, and the replay moved it again.
    #[tokio::test]
    async fn with_metrics_on_a_db_step_and_its_journal_row_still_commit_together() {
        let sql = "UPDATE acct SET balance = balance + 1 WHERE id = 'b'";
        let charge = write("charge", "t/write-then-die@1", sql);
        let wf = json!({ "name": "pay", "version": "1.0.0", "steps": [charge] });
        let (obs, store, engine) = metered_engine(wf).await;
        killed(&engine, "lone").await;
        drop(engine);
        assert_eq!(balances(&store).await, [100, 0], "the write rolled back");
        let row = store.get_step("lone", "charge").await.unwrap();
        assert_eq!(row, None);
        let text = obs.metrics.as_ref().unwrap().render_prometheus();
        let timed = "blok_sql_duration_ms_count{service=\"gw\",op=\"tx\",status=\"ok\"} 1";
        assert!(text.contains(timed), "{timed} missing from:\n{text}");
    }

    /// The same for a `transaction` block: its writes and its `__committed` marker commit at once,
    /// so a kill right after the commit leaves the block whole in the journal, never run twice.
    #[tokio::test]
    async fn with_metrics_on_a_transaction_block_commits_with_its_marker() {
        let block = json!({ "transaction": "pay", "steps": [
            write("debit", "t/write@1", "UPDATE acct SET balance = balance - 10 WHERE id = 'a'"),
            write("credit", "t/write@1", "UPDATE acct SET balance = balance + 10 WHERE id = 'b'"),
        ] });
        let wf = json!({ "name": "pay", "version": "1.0.0", "steps": [block] });
        let (_obs, store, engine) = metered_engine(wf).await;
        killed(&engine, "block").await;
        drop(engine);
        assert_eq!(balances(&store).await, [90, 10], "the block committed");
        let marker = store.get_step("block", "t0:__committed").await.unwrap();
        assert_eq!(marker, Some(json!(true)));
    }

    /// CORE-12: a runtime whose worker cannot start answers no request, so the app is not ready.
    #[tokio::test]
    async fn ready_fails_while_an_interpreter_the_app_uses_is_dead() {
        let obs = Observability::from_project(&project(&["metrics"]), Path::new("."), None, false);
        let pool = Arc::new(LocalWorkerPool::new());
        let gone = WorkerLaunch::new("runtime.bun", "/nonexistent/bun", Vec::<String>::new());
        obs.watch_interpreters(&pool, vec![Arc::new(gone)]);
        let (ready, body) = obs.readiness().evaluate().await;
        assert!(!ready, "{body}");
        assert!(body.to_string().contains("runtime.bun worker"), "{body}");
    }

    #[test]
    fn declared_errors_reach_metrics_at_zero() {
        let obs = Observability::from_project(&project(&["metrics"]), Path::new("."), None, false);
        let any = || JsonSchema::object(BTreeMap::new(), vec![]);
        let mut contract = NodeContract::new("psp/charge@1", any(), any());
        contract.errors = vec!["card_declined".to_owned()];
        obs.declare_errors(&[contract]);
        let text = obs.metrics.as_ref().unwrap().render_prometheus();
        let zero =
            r#"blok_node_errors_total{service="gw",node="psp/charge@1",code="card_declined"} 0"#;
        assert!(text.contains(zero), "{text}");
    }

    #[test]
    fn no_module_no_metrics_and_untouched_decorators() {
        let obs = Observability::from_project(&project(&[]), Path::new("."), None, false);
        assert!(obs.metrics.is_none() && obs.span_sink.is_none());
        assert!(obs.otlp_endpoint.is_none());
    }
}
