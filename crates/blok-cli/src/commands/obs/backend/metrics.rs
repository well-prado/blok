//! The app's metrics kept by the app: its own `/metrics` scraped into `blok-tsdb` every 15 s and
//! read back with `blok-promql`, for Studio's dashboards and the alert rules.

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};
use std::time::Duration;

use blok_alerting::{QueryEngine, Sample};
use blok_domain::{BlokError, ErrorCategory};
use blok_promql::{
    Engine, QueryResult, SeriesSource, When, error_json, instant_query, range_query,
};
use blok_server::PrometheusMetricsRegistry;
use blok_server::otlp_ingest::Taken;
use blok_server::studio_api::observability::{Answer, MetricsBackend};
use blok_tsdb::{APP_LABEL, Labels, TEAM_LABEL, Tsdb, TsdbOptions};
use serde_json::Value;

use super::{TEAM, instance, lock_dir, not_open, now_ms};

/// Prometheus' usual interval, and one flush of the write-ahead log per scrape.
const SCRAPE_EVERY: Duration = Duration::from_secs(15);
/// Scrapes between two passes of compaction, downsampling and retention (10 minutes).
const MAINTAIN_EVERY: u32 = 40;

/// An open store, with the lock that keeps other processes out of its folder.
struct Open {
    db: Tsdb,
    _lock: File,
}

/// The metrics store of one process. It opens on the first scrape, so replaying its log delays no
/// boot, and queries answer 503 until then.
pub struct MetricStore {
    root: PathBuf,
    target: Labels,
    open: RwLock<Option<Open>>,
    closed: AtomicBool,
}

impl std::fmt::Debug for MetricStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl MetricStore {
    /// The store in `root`, for the series of `service`.
    pub fn new(root: PathBuf, service: &str, port: Option<u16>) -> Self {
        // As Prometheus names what it scrapes: two processes of one machine are two instances.
        let instance = match port {
            Some(port) => format!("{}:{port}", instance()),
            None => instance(),
        };
        let target = [
            ("team", TEAM.to_owned()),
            ("app", service.to_owned()),
            ("job", service.to_owned()),
            ("instance", instance),
        ];
        Self {
            root,
            target: target.map(|(k, v)| (k.to_owned(), v)).into(),
            open: RwLock::new(None),
            closed: AtomicBool::new(false),
        }
    }

    /// Scrapes `registry` until the store closes.
    pub fn start(self: &Arc<Self>, registry: Arc<PrometheusMetricsRegistry>) {
        let store = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(SCRAPE_EVERY);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut scrapes = 0_u32;
            let mut last_error = None;
            while !store.closed.load(Ordering::Acquire) {
                ticks.tick().await;
                scrapes = scrapes.wrapping_add(1);
                let text = registry.render().await;
                let (writer, maintain) =
                    (Arc::clone(&store), scrapes.is_multiple_of(MAINTAIN_EVERY));
                let wrote =
                    tokio::task::spawn_blocking(move || writer.record(&text, now_ms(), maintain))
                        .await
                        .unwrap_or_else(|err| Err(err.to_string()));
                // Said once, not at every scrape of a full disk.
                let error = wrote.err();
                if let Some(why) = error.as_ref().filter(|_| error != last_error) {
                    eprintln!("[blok] metrics store: {why}");
                }
                last_error = error;
            }
        });
    }

    /// Stores one scrape taken at `at_ms`, opening the store first when it is not.
    pub fn record(&self, scrape: &str, at_ms: i64, maintain: bool) -> Result<(), String> {
        let mut open = self.open.write().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        if open.is_none() {
            *open = self.try_open()?;
        }
        let Some(Open { db, .. }) = open.as_mut() else {
            return Ok(());
        };
        let text = format!(
            "{scrape}# HELP up 1 while this process scrapes itself.\n# TYPE up gauge\nup 1\n"
        );
        let report = db
            .ingest_scrape(&text, &self.target, at_ms)
            .map_err(|e| e.to_string())?;
        if maintain {
            db.maintain(at_ms).map_err(|e| e.to_string())?;
        }
        if report.series_limited > 0 {
            return Err("the series cap is reached: new series are not kept".to_owned());
        }
        Ok(())
    }

    /// The labels of a series another service sent: kept by this app, under the sender's own `job`.
    /// Like a scrape, a label it already had by a reserved name becomes `exported_<name>`.
    fn of_sender(&self, mut labels: Labels) -> Labels {
        labels
            .entry("job".to_owned())
            .or_insert_with(|| "unknown_service".to_owned());
        for reserved in [TEAM_LABEL, APP_LABEL] {
            let own = self.target.get(reserved).cloned().unwrap_or_default();
            if let Some(sent) = labels.insert(reserved.to_owned(), own) {
                labels.insert(format!("exported_{reserved}"), sent);
            }
        }
        labels
    }

    /// `Ok(None)` while another process holds the folder.
    fn try_open(&self) -> Result<Option<Open>, String> {
        let Some((dir, lock)) = lock_dir(&self.root, "metrics").map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let db = Tsdb::open(dir, TsdbOptions::default()).map_err(|e| e.to_string())?;
        Ok(Some(Open { db, _lock: lock }))
    }

    /// Writes what is not on disk yet and gives the folder up.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let open = self
            .open
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(Open { db, _lock }) = open
            && let Err(err) = db.close()
        {
            eprintln!("[blok] metrics store: closing failed: {err}");
        }
    }

    pub fn is_open(&self) -> bool {
        self.read().is_some()
    }

    fn read(&self) -> RwLockReadGuard<'_, Option<Open>> {
        self.open.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(
        &self,
        run: impl FnOnce(&dyn SeriesSource) -> Result<String, blok_promql::Error>,
    ) -> Answer {
        let open = self.read();
        let Some(Open { db, .. }) = open.as_ref() else {
            return not_open("metrics");
        };
        match run(&Source(db)) {
            Ok(body) => Answer { status: 200, body },
            Err(err) => Answer {
                status: err.http_status(),
                body: error_json(&err),
            },
        }
    }
}

impl MetricsBackend for MetricStore {
    fn query(&self, query: &str, when: When) -> Answer {
        self.answer(|source| {
            let result = match when {
                When::At(at) => instant_query(source, query, at),
                When::Range {
                    start_ms,
                    end_ms,
                    step_ms,
                } => range_query(source, query, start_ms, end_ms, step_ms),
            };
            Ok(result?.to_json())
        })
    }

    fn part(&self, query: &str, when: When) -> Answer {
        self.answer(|source| {
            let part = Engine::default().part(source, query, when)?;
            Ok(part.to_json(when))
        })
    }

    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String> {
        let sent = blok_otlp::samples(request, now_ms());
        let samples: Vec<_> = sent
            .samples
            .into_iter()
            .map(|s| (self.of_sender(s.labels), s.time_ms, s.value))
            .collect();
        let mut open = self.open.write().unwrap_or_else(PoisonError::into_inner);
        let Some(Open { db, .. }) = open.as_mut() else {
            return Err(
                "The metrics store is not open yet, or another process holds its folder."
                    .to_owned(),
            );
        };
        let report = db
            .append_batch(samples.iter().map(|(labels, t, v)| (labels, *t, *v)))
            .map_err(|e| e.to_string())?;
        let mut taken = Taken {
            rejected: sent.rejected,
            why: sent.why,
        };
        let refused = [
            (report.series_limited, "The series cap is reached."),
            (report.out_of_bounds, "A point is too old."),
            (
                report.out_of_order,
                "A point is not newer than its series' last one.",
            ),
        ];
        for (count, why) in refused.into_iter().filter(|(count, _)| *count > 0) {
            taken.rejected += u64::try_from(count).unwrap_or(u64::MAX);
            if taken.why.is_empty() {
                why.clone_into(&mut taken.why);
            }
        }
        Ok(taken)
    }
}

impl QueryEngine for MetricStore {
    fn instant(&self, expr: &str, at_ms: i64) -> Result<Vec<Sample>, BlokError> {
        let open = self.read();
        let Some(Open { db, .. }) = open.as_ref() else {
            return Err(failed("the metrics store is not open"));
        };
        let result =
            instant_query(&Source(db), expr, at_ms).map_err(|err| failed(&err.to_string()))?;
        samples_of(result)
    }
}

/// An answer as the alert rules read it.
pub(super) fn samples_of(result: QueryResult) -> Result<Vec<Sample>, BlokError> {
    match result {
        QueryResult::Vector(samples) => Ok(samples
            .into_iter()
            .map(|s| Sample {
                labels: s.labels,
                value: s.value,
            })
            .collect()),
        // Prometheus alerts on a scalar expression as one sample with no labels.
        QueryResult::Scalar { value, .. } => Ok(vec![Sample {
            labels: blok_alerting::Labels::new(),
            value,
        }]),
        QueryResult::Matrix(_) => Err(failed("an alert expression cannot be a range vector")),
    }
}

pub(super) fn failed(message: &str) -> BlokError {
    BlokError::new(
        "metrics_query_failed",
        message,
        "alerting.query",
        ErrorCategory::Internal,
    )
}

/// `blok-tsdb` as the series source of `blok-promql`.
struct Source<'a>(&'a Tsdb);

impl SeriesSource for Source<'_> {
    fn select(
        &self,
        matchers: &[blok_promql::Matcher],
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<blok_promql::Series>, blok_promql::Error> {
        let failed = |err: blok_tsdb::TsdbError| blok_promql::Error::Source(err.to_string());
        let matchers = matchers
            .iter()
            .map(|m| blok_tsdb::Matcher::new(match_op(m.op()), m.name(), m.value()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(failed)?;
        let series = self
            .0
            .team(TEAM)
            .select(&matchers, start_ms, end_ms)
            .map_err(failed)?;
        Ok(series
            .into_iter()
            .map(|s| blok_promql::Series {
                labels: s.labels,
                samples: s.samples,
            })
            .collect())
    }
}

fn match_op(op: blok_promql::MatchOp) -> blok_tsdb::MatchOp {
    match op {
        blok_promql::MatchOp::Eq => blok_tsdb::MatchOp::Eq,
        blok_promql::MatchOp::Neq => blok_tsdb::MatchOp::Neq,
        blok_promql::MatchOp::Re => blok_tsdb::MatchOp::Re,
        blok_promql::MatchOp::Nre => blok_tsdb::MatchOp::Nre,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const T0: i64 = 1_700_000_000_000;

    fn body(answer: &Answer) -> Value {
        serde_json::from_str(&answer.body).unwrap()
    }

    #[test]
    fn a_scrape_is_queried_and_outlives_a_restart() {
        let root = tempfile::tempdir().unwrap();
        let store = MetricStore::new(root.path().to_owned(), "shop", None);
        assert_eq!(store.query("up", When::At(T0)).status, 503, "not open yet");
        for i in 0..5 {
            let scrape = format!(
                "# TYPE blok_workflow_runs_total counter\nblok_workflow_runs_total{{workflow=\"pay\"}} {}\n",
                i * 30
            );
            store.record(&scrape, T0 + i * 15_000, false).unwrap();
        }
        let at = T0 + 60_000;
        let rate = store.query("sum(rate(blok_workflow_runs_total[1m]))", When::At(at));
        assert_eq!(rate.status, 200, "{}", rate.body);
        let value = body(&rate)["data"]["result"][0]["value"][1].clone();
        let per_second: f64 = value.as_str().unwrap().parse().unwrap();
        assert!((per_second - 2.0).abs() < 1e-9, "{per_second}");
        assert_eq!(store.query("topk(1, up)", When::At(at)).status, 422);
        assert_eq!(store.query("sum(", When::At(at)).status, 400);
        let up = store.instant("up{job=\"shop\"}", at).unwrap();
        assert_eq!(up.len(), 1);
        store.close();
        assert_eq!(store.query("up", When::At(at)).status, 503, "closed");

        let again = MetricStore::new(root.path().to_owned(), "shop", None);
        again.record("", T0 + 75_000, false).unwrap();
        let range = again.query(
            "up",
            When::Range {
                start_ms: T0,
                end_ms: at,
                step_ms: 15_000,
            },
        );
        let values = body(&range)["data"]["result"][0]["values"].clone();
        assert_eq!(values.as_array().unwrap().len(), 5, "{}", range.body);
    }

    #[test]
    fn metrics_sent_over_otlp_are_queried_beside_the_apps_own() {
        let root = tempfile::tempdir().unwrap();
        let store = MetricStore::new(root.path().to_owned(), "shop", None);
        let request = json!({ "resourceMetrics": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "worker" } }] },
            "scopeMetrics": [{ "metrics": [{ "name": "jobs", "sum": {
                "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [
                    { "timeUnixNano": T0.saturating_mul(1_000_000).to_string(), "asInt": "7",
                      "attributes": [{ "key": "app", "value": { "stringValue": "other" } }] }
                ] } }] }]
        }] });
        assert!(
            store.ingest_otlp(&request).is_err(),
            "not open: send it again"
        );
        store.record("", T0, false).unwrap();
        assert_eq!(store.ingest_otlp(&request), Ok(Taken::default()));
        let found = store.query(
            "jobs_total{job=\"worker\",app=\"shop\",exported_app=\"other\"}",
            When::At(T0),
        );
        assert_eq!(
            body(&found)["data"]["result"][0]["value"][1],
            "7",
            "{}",
            found.body
        );
        // The same request again: its point is already there, so it says so and keeps one.
        assert_eq!(store.ingest_otlp(&request).unwrap().rejected, 1);
    }

    #[test]
    fn a_second_process_waits_for_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let first = MetricStore::new(root.path().to_owned(), "shop", None);
        first.record("", T0, false).unwrap();
        let second = MetricStore::new(root.path().to_owned(), "shop", None);
        second.record("", T0, false).unwrap();
        assert!(!second.is_open());
        first.close();
        second.record("", T0 + 15_000, false).unwrap();
        assert!(second.is_open());
    }
}
