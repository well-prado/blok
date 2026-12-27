//! The app's log lines kept by the app: what `blokctl serve` writes on stderr and what handlers
//! print go through a bounded queue to one thread, which stores them in `blok-logs` and indexes
//! them. A request never waits for it: when the queue is full the line is only on stderr.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use blok_logs::{Config, Count, Counted, Error, LogStore, Query, parse_ndjson_line, parse_otlp};
use blok_server::otlp_ingest::Taken;
use blok_server::studio_api::observability::{Answer, LogCount, LogSearch, LogsBackend};
use serde_json::{Value, json};

use super::{TEAM, instance, lock_dir, not_open, now_ms};

/// Lines waiting for the writer; past it they are dropped and counted.
const QUEUE: usize = 10_000;
/// How long the writer gathers lines before one `fsync` and one index commit.
const GATHER: Duration = Duration::from_secs(1);
/// The most lines written at once.
const BATCH: usize = 5_000;
const LIMITS_EVERY: Duration = Duration::from_mins(1);

/// A line as it was written, and when.
struct Raw {
    at_ns: i64,
    text: String,
    /// The language of the handler that printed it; `None`: the server's own NDJSON line.
    runtime: Option<String>,
}

/// The log store of one process.
pub struct LogBackend {
    root: PathBuf,
    service: String,
    replica: String,
    queue: SyncSender<Raw>,
    pending: Mutex<Option<Receiver<Raw>>>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
    store: RwLock<Option<Arc<LogStore>>>,
    dropped: AtomicU64,
    stop: AtomicBool,
}

impl std::fmt::Debug for LogBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogBackend")
            .field("root", &self.root)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

impl LogBackend {
    pub fn new(root: PathBuf, service: &str) -> Self {
        let (queue, pending) = sync_channel(QUEUE);
        Self {
            root,
            service: service.to_owned(),
            replica: instance(),
            queue,
            pending: Mutex::new(Some(pending)),
            writer: Mutex::new(None),
            store: RwLock::new(None),
            dropped: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        }
    }

    /// Queues one line; never blocks.
    pub fn push(&self, text: String, runtime: Option<&str>) {
        let raw = Raw {
            at_ns: now_ms().saturating_mul(1_000_000),
            text,
            runtime: runtime.map(str::to_owned),
        };
        if self.queue.try_send(raw).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Starts the writer thread (once).
    pub fn start(self: &Arc<Self>) {
        let Some(lines) = locked(&self.pending).take() else {
            return;
        };
        let backend = Arc::clone(self);
        let writer = std::thread::Builder::new()
            .name("blok-logs".to_owned())
            .spawn(move || backend.write(&lines));
        match writer {
            Ok(writer) => *locked(&self.writer) = Some(writer),
            Err(err) => eprintln!("[blok] log store: {err}"),
        }
    }

    /// Stores what is queued and gives the folder up.
    pub fn close(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(writer) = locked(&self.writer).take() {
            let _ = writer.join();
        }
    }

    fn write(&self, lines: &Receiver<Raw>) {
        let mut lock = None;
        let mut limits_at: Option<Instant> = None;
        let mut last_error = None;
        loop {
            let stopping = self.stop.load(Ordering::Acquire);
            if lock.is_none() {
                match self.open() {
                    Ok(opened) => lock = opened,
                    Err(why) => say_once(&mut last_error, Some(why)),
                }
            }
            // Without the folder the lines wait in the queue, and past it are dropped.
            if lock.is_some() {
                let batch = gather(lines, if stopping { Duration::ZERO } else { GATHER });
                let due = limits_at.is_none_or(|t| t.elapsed() >= LIMITS_EVERY);
                if due {
                    limits_at = Some(Instant::now());
                }
                let more = batch.len() == BATCH;
                say_once(&mut last_error, self.store_batch(&batch, due).err());
                if stopping && more {
                    continue;
                }
            } else if !stopping {
                std::thread::sleep(GATHER);
            }
            if stopping {
                break;
            }
        }
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = None;
        drop(lock);
    }

    /// Opens the store (`Ok(None)`: another process holds the folder); the lock lives as long as
    /// the returned file.
    fn open(&self) -> Result<Option<File>, String> {
        let Some((dir, lock)) = lock_dir(&self.root, "logs").map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let store = LogStore::open(Config::new(dir)).map_err(|e| e.to_string())?;
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(store));
        Ok(Some(lock))
    }

    fn store_batch(&self, batch: &[Raw], limits: bool) -> Result<(), String> {
        let Some(store) = self.opened() else {
            return Ok(());
        };
        let mut lines: Vec<_> = batch.iter().map(|raw| self.line(raw)).collect();
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            let message = format!("{dropped} log lines were not stored: the queue was full");
            let text = json!({ "level": "warn", "msg": message }).to_string();
            lines.push(self.line(&Raw {
                at_ns: now_ms().saturating_mul(1_000_000),
                text,
                runtime: None,
            }));
        }
        let run = || -> Result<(), Error> {
            if !lines.is_empty() {
                store.ingest(TEAM, &lines)?;
            }
            // Also what a crash left in the raw log.
            store.index_pending(TEAM)?;
            if limits {
                store.enforce_limits(TEAM)?;
            }
            Ok(())
        };
        run().map_err(|e| e.to_string())
    }

    fn line(&self, raw: &Raw) -> blok_logs::LogLine {
        let mut line = parse_ndjson_line(&raw.text, raw.at_ns);
        if line.app.is_empty() {
            line.app.clone_from(&self.service);
        }
        if line.replica.is_empty() {
            line.replica.clone_from(&self.replica);
        }
        match raw.runtime.as_deref() {
            Some(runtime) => {
                if line.source.is_empty() {
                    "handler".clone_into(&mut line.source);
                }
                if line.level.is_empty() {
                    "info".clone_into(&mut line.level);
                }
                if !runtime.is_empty() {
                    line.add_label("runtime", runtime);
                }
            }
            None if line.source.is_empty() => "blokctl".clone_into(&mut line.source),
            None => {}
        }
        line
    }

    fn opened(&self) -> Option<Arc<LogStore>> {
        self.store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Prints an error when it is not the one printed last, straight to stderr: through the logger it
/// would come back here.
fn say_once(last: &mut Option<String>, error: Option<String>) {
    if let Some(why) = error.as_ref().filter(|_| error != *last) {
        eprintln!("[blok] log store: {why}");
    }
    *last = error;
}

/// Waits up to `wait` for a line, then takes what came with it, up to [`BATCH`].
fn gather(lines: &Receiver<Raw>, wait: Duration) -> Vec<Raw> {
    let until = Instant::now() + wait;
    let mut batch = Vec::new();
    while batch.len() < BATCH {
        match lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(line) => batch.push(line),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    batch
}

fn ns(ms: i64) -> i64 {
    ms.saturating_mul(1_000_000)
}

fn query(search: &LogSearch) -> Query {
    Query {
        text: search.text.clone(),
        levels: search.levels.clone(),
        app: search.app.clone(),
        trace_id: search.trace_id.clone(),
        run_id: search.run_id.clone(),
        start_ns: search.start_ms.map(ns),
        end_ns: search.end_ms.map(ns),
        limit: search.limit,
        ..Query::default()
    }
}

fn refused(err: &Error) -> Answer {
    let (status, kind) = match err {
        Error::InvalidQuery(_) => (400, "bad_data"),
        _ => (500, "internal"),
    };
    let body = json!({ "status": "error", "errorType": kind, "error": err.to_string() });
    Answer {
        status,
        body: body.to_string(),
    }
}

/// A count in the Prometheus HTTP API's shapes, so whatever draws a metric draws it: a matrix
/// with a step, else a vector at the end of the time asked for.
fn series(counted: &Counted, count: &LogCount, now_ms: i64) -> Value {
    let end_ms = count.search.end_ms.unwrap_or(now_ms);
    let result: Vec<Value> = counted
        .groups
        .iter()
        .map(|group| {
            let metric: BTreeMap<_, _> = count.by.iter().zip(&group.value).collect();
            if count.step_ms.is_none() {
                return json!({ "metric": metric, "value": [end_ms / 1_000, group.total.to_string()] });
            }
            let values: Vec<Value> = group
                .points
                .iter()
                .map(|(at, value)| json!([seconds(*at), value.to_string()]))
                .collect();
            json!({ "metric": metric, "values": values })
        })
        .collect();
    let kind = if count.step_ms.is_some() {
        "matrix"
    } else {
        "vector"
    };
    let mut body = json!({ "status": "success", "data": { "resultType": kind, "result": result } });
    if counted.other_values > 0 {
        body["warnings"] = json!([format!(
            "{} more values of {}, in {} lines, are not shown",
            counted.other_values,
            count.by.as_deref().unwrap_or_default(),
            counted.other_lines
        )]);
    }
    body
}

/// Unix seconds, whole when they are.
fn seconds(at_ns: i64) -> Value {
    let ms = at_ns / 1_000_000;
    if ms % 1_000 == 0 {
        return json!(ms / 1_000);
    }
    // A date's milliseconds are far below 2^53.
    #[allow(clippy::cast_precision_loss)]
    let seconds = ms as f64 / 1_000.0;
    json!(seconds)
}

impl LogsBackend for LogBackend {
    fn search(&self, search: &LogSearch) -> Answer {
        let Some(store) = self.opened() else {
            return not_open("log");
        };
        match store.search(TEAM, &query(search)) {
            Ok(hits) => {
                let lines: Vec<Value> = hits.into_iter().map(|hit| line_row(hit.line)).collect();
                Answer {
                    status: 200,
                    body: json!({ "lines": lines }).to_string(),
                }
            }
            Err(err) => refused(&err),
        }
    }

    fn count(&self, count: &LogCount) -> Answer {
        let Some(store) = self.opened() else {
            return not_open("log");
        };
        let ask = Count {
            filter: query(&count.search),
            by: count.by.clone(),
            sum: count.sum.clone(),
            step_ns: count.step_ms.map(ns),
            groups: count.search.limit,
        };
        match store.count(TEAM, &ask) {
            Ok(counted) => Answer {
                status: 200,
                body: series(&counted, count, now_ms()).to_string(),
            },
            Err(err) => refused(&err),
        }
    }

    /// On disk when it returns; the writer thread indexes them within a second.
    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String> {
        let store = self
            .opened()
            .ok_or("The log store is not open yet, or another process holds its folder.")?;
        let now_ns = now_ms().saturating_mul(1_000_000);
        let mut lines = parse_otlp(request, now_ns);
        for line in &mut lines {
            set_default(&mut line.app, "unknown_service");
            set_default(&mut line.source, "otlp");
        }
        match store.ingest(TEAM, &lines) {
            Ok(_) => Ok(Taken::default()),
            // Sending them again would not help: reported as rejected, as OTLP asks.
            Err(err @ Error::OverDiskCap { .. }) => Ok(Taken {
                rejected: u64::try_from(lines.len()).unwrap_or(u64::MAX),
                why: err.to_string(),
            }),
            Err(err) => Err(err.to_string()),
        }
    }
}

fn set_default(slot: &mut String, value: &str) {
    if slot.is_empty() {
        value.clone_into(slot);
    }
}

/// A line as Studio reads it.
pub(crate) fn line_row(line: blok_logs::LogLine) -> Value {
    let mut labels = line.labels;
    for (name, value) in [("source", line.source), ("replica", line.replica)] {
        if !value.is_empty() {
            labels.entry(name.to_owned()).or_insert(value);
        }
    }
    let mut row = json!({
        "time": line.time_ns / 1_000_000,
        "level": line.level,
        "app": line.app,
        "message": line.message,
        "labels": labels,
    });
    for (name, value) in [("trace_id", line.trace_id), ("run_id", line.run_id)] {
        if !value.is_empty() {
            row[name] = json!(value);
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(backend: &LogBackend, text: &str) -> Vec<Value> {
        let search = LogSearch {
            text: text.to_owned(),
            limit: 10,
            ..LogSearch::default()
        };
        let answer = backend.search(&search);
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body: Value = serde_json::from_str(&answer.body).unwrap();
        body["lines"].as_array().unwrap().clone()
    }

    #[test]
    fn a_line_is_found_after_a_restart_and_none_is_lost_on_close() {
        let root = tempfile::tempdir().unwrap();
        let first = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        assert_eq!(first.search(&LogSearch::default()).status, 503);
        first.start();
        first.push(
            json!({ "level": "error", "service": "shop", "msg": "card declined", "trace_id": "AB12" })
                .to_string(),
            None,
        );
        first.push("charging the card".to_owned(), Some("runtime.nodejs"));
        first.close();

        let again = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        again.start();
        while again.opened().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let declined = found(&again, "declined");
        assert_eq!(declined.len(), 1);
        assert_eq!(declined[0]["trace_id"], "ab12");
        assert_eq!(declined[0]["level"], "error");
        let printed = found(&again, "charging");
        assert_eq!(printed[0]["app"], "shop");
        assert_eq!(printed[0]["labels"]["runtime"], "runtime.nodejs");
        let search = LogSearch {
            text: "nope:1".to_owned(),
            ..LogSearch::default()
        };
        assert_eq!(again.search(&search).status, 400);
        again.close();
    }

    #[test]
    fn lines_sent_over_otlp_are_found_beside_the_apps_own() {
        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        let request = json!({ "resourceLogs": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "worker" } }] },
            "scopeLogs": [{ "logRecords": [
                { "severityNumber": 17, "body": { "stringValue": "job crashed" }, "traceId": "AB12" }
            ] }]
        }, { "scopeLogs": [{ "logRecords": [{ "body": { "stringValue": "nameless" } }] }] }] });
        assert!(
            backend.ingest_otlp(&request).is_err(),
            "not open: send it again"
        );
        backend.start();
        while backend.opened().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(backend.ingest_otlp(&request), Ok(Taken::default()));
        backend.close();

        let again = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        again.start();
        while again.opened().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let crashed = found(&again, "crashed");
        assert_eq!(crashed.len(), 1);
        assert_eq!(
            (&crashed[0]["app"], &crashed[0]["level"]),
            (&json!("worker"), &json!("error"))
        );
        assert_eq!(crashed[0]["labels"]["source"], "otlp");
        assert_eq!(found(&again, "nameless")[0]["app"], "unknown_service");
        again.close();
    }

    #[test]
    fn lines_are_counted_in_the_shapes_of_a_metrics_query() {
        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        assert_eq!(backend.count(&LogCount::default()).status, 503);
        for (at, level, ms) in [
            (1_766_275_200_000_i64, "error", 5),
            (1_766_275_260_000, "info", 7),
            (1_766_282_400_000, "error", 30),
        ] {
            let line = json!({ "tsMs": at, "level": level, "msg": "charged", "ms": ms });
            backend.push(line.to_string(), None);
        }
        backend.start();
        backend.close();

        let again = Arc::new(LogBackend::new(root.path().to_owned(), "shop"));
        again.start();
        while again.opened().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ask = |count: &LogCount| -> (u16, Value) {
            let answer = again.count(count);
            (answer.status, serde_json::from_str(&answer.body).unwrap())
        };
        let mut count = LogCount {
            by: Some("level".to_owned()),
            step_ms: Some(3_600_000),
            ..LogCount::default()
        };
        let (_, hourly) = ask(&count);
        let errors = json!({ "metric": { "level": "error" }, "values": [
            [1_766_275_200, "1"], [1_766_278_800, "0"], [1_766_282_400, "1"]
        ] });
        assert_eq!(hourly["data"]["resultType"], "matrix");
        assert_eq!(hourly["data"]["result"][0], errors);
        assert_eq!(hourly.get("warnings"), None);

        count.step_ms = None;
        count.sum = Some("ms".to_owned());
        count.search.limit = 1;
        count.search.end_ms = Some(1_766_300_000_000);
        let (_, summed) = ask(&count);
        let one = json!([{ "metric": { "level": "error" }, "value": [1_766_300_000, "35"] }]);
        assert_eq!(
            summed["data"],
            json!({ "resultType": "vector", "result": one })
        );
        assert_eq!(
            summed["warnings"][0],
            "1 more values of level, in 1 lines, are not shown"
        );
        count.step_ms = Some(1);
        assert_eq!(ask(&count).0, 400);
        again.close();
    }

    #[test]
    fn a_full_queue_drops_the_line_instead_of_waiting() {
        let backend = LogBackend::new(PathBuf::from("unused"), "shop");
        for _ in 0..QUEUE + 3 {
            backend.push("x".to_owned(), None);
        }
        assert_eq!(backend.dropped.load(Ordering::Relaxed), 3);
    }
}
