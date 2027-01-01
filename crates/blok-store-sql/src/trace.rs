//! Port 5/6: `TraceStore` implementation over `SqlStore` (runs & spans for Studio / Blok Cloud).
//!
//! Traces are observability, not durability: `save_run` / `save_span` only queue the row, and a
//! background task writes everything queued, off the request path. Every read writes the queue
//! first, so it sees every run saved before it. A writer that falls behind drops new rows rather
//! than holding them all in memory, as an OpenTelemetry batch processor does.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, Span};
use blok_engine::{
    DeletedRuns, ExternalSpan, PathStep, RunFacts, RunPage, RunRow, RunSearch, RunState,
    TOO_LARGE_VALUE, TraceQuery, TraceRun, TraceSpan, TraceStore, is_try,
};
use sqlx::AssertSqlSafe;
use sqlx::{AnyConnection, Connection, Row};

use crate::run_counts::{self, COUNTS_EVERY, RunCounts};
use crate::run_labels::{self, Labelled};
use crate::seal::{Place, opened, sealed};
use crate::store::{SqlStore, from_i64, is_sqlite_busy, map_json_err, map_sql_err, to_i64};

/// How long after a write the database had no room for (locked, away) the next one tries.
const TRY_AGAIN: Duration = Duration::from_secs(1);

/// How long the background writer waits for more rows, so one transaction carries many runs.
const BATCH_WINDOW: Duration = Duration::from_millis(10);

/// Most text of steps' values waiting at once; past it a span is written without them.
const MAX_QUEUED_VALUES: usize = 32 * 1024 * 1024;

/// Rows per transaction. A span locks its run until the commit, and Postgres holds about 64 locks
/// per connection, shared by all: one transaction of a whole backlog ran out of them.
const ROWS_PER_TX: usize = 256;

/// Whole runs per statement.
const WHOLE_PER_STATEMENT: usize = 500;

/// Most rows waiting at once; past it new rows are dropped until the writer catches up.
const MAX_QUEUED: usize = 50_000;

/// A run this slow keeps its trace whatever the load.
const SLOW_MS: f64 = 1000.0;

/// How far apart the kept runs are of a cron or a channel that finds nothing to do.
const IDLE_EVERY_MS: u64 = 60_000;

/// Of the plain runs a second keeps, one workflow takes at most one in this many...
const WORKFLOW_SHARE: u64 = 20;
/// ...or this many, when that is more.
const WORKFLOW_LEAST: u64 = 10;

/// Trace rows waiting for the background writer.
#[derive(Debug, Default)]
pub(crate) struct TraceQueue {
    rows: Mutex<Vec<TraceRow>>,
    /// The text of steps' values among `rows`.
    values_queued: AtomicUsize,
    /// Runs whose rows are written and whose numbers and tags are not yet.
    labels: Mutex<Vec<Labelled>>,
    /// A write of what a locked SQLite file did not take is on its way.
    trying_again: AtomicBool,
    /// One writer at a time, so spans keep their order within a run.
    writer: tokio::sync::Mutex<()>,
    /// The last background write that failed, reported by the next `flush`.
    failed: Mutex<Option<BlokError>>,
    /// Rows dropped since the last write, because the queue was full.
    dropped: AtomicU64,
    /// Since boot: rows written, dropped on a full queue, and lost with a failed write (ADR 0031).
    written_total: AtomicU64,
    dropped_total: AtomicU64,
    failed_total: AtomicU64,
    /// Most plain runs kept per second; 0 keeps them all (see [`SqlStore::keep_plain_runs`]).
    plain_per_second: AtomicU64,
    plain_kept: Mutex<PlainKept>,
    /// When the last idle run of each workflow that was kept started.
    idle_kept: Mutex<HashMap<String, u64>>,
    left_out_total: AtomicU64,
    /// Every run counted by duration, and the ones left out.
    counts: RunCounts,
}

impl TraceQueue {
    /// Takes one of the second's places for a plain run of `workflow`, if it and the process have
    /// one left.
    fn has_place(&self, workflow: &str, at_ms: u64) -> bool {
        let most = self.plain_per_second.load(Ordering::Relaxed);
        if most == 0 {
            return true;
        }
        lock(&self.plain_kept).take(workflow, at_ms / 1000, most)
    }

    /// Whether an idle run of `workflow` is the first in [`IDLE_EVERY_MS`] (BLOK-557): a cron of
    /// every second that finds nothing to do wrote 86,400 runs a day.
    fn is_idle_due(&self, workflow: &str, at_ms: u64) -> bool {
        self.plain_per_second.load(Ordering::Relaxed) == 0 || self.is_minute_due(workflow, at_ms)
    }

    fn is_minute_due(&self, workflow: &str, at_ms: u64) -> bool {
        let mut kept = lock(&self.idle_kept);
        let last = kept.get(workflow);
        let due = last.is_none_or(|last| at_ms.abs_diff(*last) >= IDLE_EVERY_MS);
        if due {
            kept.insert(workflow.to_owned(), at_ms);
        }
        due
    }

    fn keeps(&self, run: &TraceRun) -> bool {
        let (workflow, at_ms) = (run.workflow_id.as_str(), run.started_at_ms);
        if run.facts.continuous && (run.facts.idle || !run.ok) {
            // One a minute of the still passes and of each error, however slow (ADR 0083).
            let code = run.error_code.as_deref().unwrap_or_default();
            return self.is_minute_due(&format!("{workflow} {code}"), at_ms);
        }
        stands_out(run)
            || (!run.facts.idle || self.is_idle_due(workflow, at_ms))
                && self.has_place(workflow, at_ms)
    }
}

/// The plain runs kept in one second, in all and of each workflow.
#[derive(Debug, Default)]
struct PlainKept {
    second: u64,
    total: u64,
    of: HashMap<String, u64>,
}

impl PlainKept {
    fn take(&mut self, workflow: &str, second: u64, most: u64) -> bool {
        if self.second != second {
            self.second = second;
            self.total = 0;
            self.of.clear();
        }
        if self.total >= most {
            return false;
        }
        // One route polled all day must not fill the disk nor push the others out (BLOK-384).
        let own = (most / WORKFLOW_SHARE).max(WORKFLOW_LEAST);
        match self.of.get_mut(workflow) {
            Some(kept) if *kept >= own => return false,
            Some(kept) => *kept += 1,
            None => {
                self.of.insert(workflow.to_owned(), 1);
            }
        }
        self.total += 1;
        true
    }
}

/// A run worth its trace whatever the load: it failed, it was slow, or another service's trace
/// holds it as a child, which would show a hole.
fn stands_out(run: &TraceRun) -> bool {
    !run.ok || run.duration_ms >= SLOW_MS || run.parent_span_id.is_some()
}

#[derive(Debug)]
enum TraceRow {
    Run(TraceRun),
    /// A run nothing else is saved under the id of, with its spans.
    Whole(Box<WholeRun>),
    Span {
        run_id: String,
        span_json: String,
        recorded_at_ms: u64,
    },
}

/// Where the values of a run's span are sealed for.
fn values_of<'a>(run_id: &'a str, span: &'a Span) -> Place<'a> {
    Place {
        run_id,
        column: "values",
        key: span.path.as_deref().unwrap_or_default(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SqlStore {
    /// Keeps the traces of at most `per_second` plain runs a second: ones that succeeded, were not
    /// journaled, took under a second and belong to no caller's trace; of one workflow, at most a
    /// twentieth of them, or 10 when that is more. Every other run keeps its own. 0 keeps them all.
    pub fn keep_plain_runs(&self, per_second: u32) {
        self.traces
            .plain_per_second
            .store(u64::from(per_second), Ordering::Relaxed);
    }

    fn stored_span(&self, saved: TraceSpan) -> StoredSpan {
        let TraceSpan {
            run_id,
            span,
            values,
            ..
        } = saved;
        let text = values.and_then(|values| serde_json::to_string(&values).ok());
        let text = text.filter(|text| {
            let queued = &self.traces.values_queued;
            queued.fetch_add(text.len(), Ordering::Relaxed) + text.len() <= MAX_QUEUED_VALUES
        });
        let place = values_of(&run_id, &span);
        let values = text.and_then(|text| sealed(self.seal(), &place, text).ok());
        StoredSpan { span, values }
    }

    fn queue_trace(&self, row: TraceRow) {
        let first = {
            let mut rows = lock(&self.traces.rows);
            if rows.len() >= MAX_QUEUED {
                self.traces.dropped.fetch_add(1, Ordering::Relaxed);
                self.traces.dropped_total.fetch_add(1, Ordering::Relaxed);
                return;
            }
            rows.push(row);
            rows.len() == 1
        };
        // A row that finds the queue non-empty rides with the write already scheduled.
        if first {
            let store = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(BATCH_WINDOW).await;
                store.write_traces_behind().await;
            });
        }
    }

    /// Counts a run, and sees that the counts reach the database a few seconds later.
    fn count_run(&self, run: &TraceRun, left_out: bool) {
        if !is_try(&run.run_id) && self.traces.counts.add(run, left_out) {
            let store = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(COUNTS_EVERY).await;
                store.write_counts_behind().await;
            });
        }
    }

    async fn write_counts_behind(&self) {
        let _writer = self.traces.writer.lock().await;
        self.traces.counts.written_next();
        if let Err(err) = self.write_counts().await {
            *lock(&self.traces.failed) = Some(err);
        }
    }

    /// Adds the counts to the database's; ones it does not take wait for the next time. The caller
    /// holds `writer`.
    async fn write_counts(&self) -> Result<(), BlokError> {
        let counts = self.traces.counts.take();
        if counts.is_empty() {
            return Ok(());
        }
        let written = match self.conn().await {
            Ok(mut conn) => run_counts::write(&mut conn, &counts).await,
            Err(err) => Err(err),
        };
        if written.is_err() {
            self.traces.counts.put_back(counts);
        }
        written
    }

    /// The background write; its failure is kept before another write may begin, for that one to
    /// report. Rows that wait for a locked file are no failure: they are tried again.
    async fn write_traces_behind(&self) {
        let _writer = self.traces.writer.lock().await;
        if let Err(Unwritten::Lost(err)) = self.write_rows().await {
            *lock(&self.traces.failed) = Some(err);
        }
    }

    /// The caller holds `writer`.
    async fn write_rows(&self) -> Result<(), Unwritten> {
        let rows = std::mem::take(&mut *lock(&self.traces.rows));
        let values = self.traces.values_queued.swap(0, Ordering::Relaxed);
        let mut labels = std::mem::take(&mut *lock(&self.traces.labels));
        if rows.is_empty() && labels.is_empty() {
            return Ok(());
        }
        let dropped = self.traces.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            eprintln!("[blok] trace writer fell behind: dropped {dropped} trace rows");
        }
        let mut conn = match self.conn().await {
            Ok(conn) => conn,
            Err(err) => {
                self.traces
                    .failed_total
                    .fetch_add(rows.len() as u64, Ordering::Relaxed);
                return Err(err.into());
            }
        };
        labels.extend(labelled(&rows));
        let (whole, mut rows) = self.take_whole(rows);
        let mut written = Ok(());
        for batch in whole.chunks(WHOLE_PER_STATEMENT) {
            let saved = insert_whole(&mut conn, batch).await;
            self.count_written(batch.len(), saved.is_ok());
            written = saved.map_err(Unwritten::Lost).and(written);
        }
        while !rows.is_empty() {
            let chunk = rows.get(..ROWS_PER_TX).unwrap_or(&rows);
            let size = chunk.len();
            match self.write_traces(&mut conn, chunk).await {
                Err(Unwritten::Locked(err)) => {
                    self.keep_for_later(rows, values, labels);
                    return Err(Unwritten::Locked(err));
                }
                // A chunk that fails loses its own rows only.
                saved => {
                    self.count_written(size, saved.is_ok());
                    written = saved.and(written);
                }
            }
            rows.drain(..size);
        }
        written.and(self.write_labels(&mut conn, labels).await)
    }

    async fn write_labels(
        &self,
        conn: &mut AnyConnection,
        mut labels: Vec<Labelled>,
    ) -> Result<(), Unwritten> {
        let mut written = Ok(());
        while !labels.is_empty() {
            let size = labels.len().min(ROWS_PER_TX);
            let mut tx = match self.begin_write(conn).await {
                Err(Unwritten::Locked(err)) => {
                    self.keep_for_later(Vec::new(), 0, labels);
                    return Err(Unwritten::Locked(err));
                }
                begun => begun?,
            };
            let chunk = labels.get(..size).unwrap_or_default();
            let saved = match run_labels::write(&mut tx, chunk).await {
                Ok(()) => tx.commit().await,
                Err(err) => Err(err),
            };
            written = written.and(saved.map_err(|e| map_sql_err("trace.labels", &e).into()));
            labels.drain(..size);
        }
        written
    }

    fn count_written(&self, rows: usize, written: bool) {
        let counter = if written {
            &self.traces.written_total
        } else {
            &self.traces.failed_total
        };
        counter.fetch_add(rows as u64, Ordering::Relaxed);
    }

    /// Puts what a locked file did not take back before the rows queued since, and sees that it is
    /// tried again. The caller holds `writer`, so the spans of a run keep their order.
    fn keep_for_later(&self, mut rows: Vec<TraceRow>, values: usize, labels: Vec<Labelled>) {
        {
            let mut queued = lock(&self.traces.rows);
            rows.append(&mut queued);
            *queued = rows;
        }
        self.traces
            .values_queued
            .fetch_add(values, Ordering::Relaxed);
        lock(&self.traces.labels).extend(labels);
        if !self.traces.trying_again.swap(true, Ordering::AcqRel) {
            let store = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(TRY_AGAIN).await;
                store.traces.trying_again.store(false, Ordering::Release);
                store.write_traces_behind().await;
            });
        }
    }

    /// Begins a transaction of the writer. Traces are not replayed: a crash may lose the last few
    /// ms of them, never corrupt anything, and on Postgres the batch stops holding a pooled
    /// connection through the WAL flush. On SQLite the write lock comes up front: a transaction
    /// that reads first and finds another process wrote since fails at once, without the wait of
    /// `busy_timeout` (BLOK-533).
    async fn begin_write<'c>(
        &self,
        conn: &'c mut AnyConnection,
    ) -> Result<sqlx::Transaction<'c, sqlx::Any>, Unwritten> {
        let fail = |e: sqlx::Error| map_sql_err("trace.write.begin", &e);
        if !self.is_postgres {
            return conn.begin_with("BEGIN IMMEDIATE").await.map_err(|e| {
                if is_sqlite_busy(&e) {
                    Unwritten::Locked(fail(e))
                } else {
                    Unwritten::Lost(fail(e))
                }
            });
        }
        let mut tx = conn.begin().await.map_err(fail)?;
        sqlx::query("SET LOCAL synchronous_commit = off")
            .execute(&mut *tx)
            .await
            .map_err(fail)?;
        Ok(tx)
    }

    /// What the history keeps of a run: not who its caller was, which a sealed journal seals.
    fn shown_run(&self, mut run: TraceRun) -> TraceRun {
        if self.seal().is_some() {
            run.facts.subject = None;
        }
        run
    }

    /// The whole runs of a batch as the JSON Postgres reads them from, and the rows left. A run
    /// whose text has a NUL goes row by row, since a Postgres `json` value cannot be read with one;
    /// so do all of them on SQLite.
    fn take_whole(&self, rows: Vec<TraceRow>) -> (Vec<String>, Vec<TraceRow>) {
        let mut whole = Vec::new();
        let mut rest = Vec::new();
        for row in rows {
            let TraceRow::Whole(saved) = row else {
                rest.push(row);
                continue;
            };
            let json = self.is_postgres.then(|| serde_json::to_string(&saved));
            match json {
                Some(Ok(json)) if !json.contains("\\u0000") => whole.push(json),
                _ => rest.extend(saved.apart()),
            }
        }
        (whole, rest)
    }

    async fn write_traces(
        &self,
        conn: &mut AnyConnection,
        rows: &[TraceRow],
    ) -> Result<(), Unwritten> {
        let (runs, spans) = split(rows);
        let mut tx = self.begin_write(conn).await?;
        if self.is_postgres {
            lock_runs(&mut tx, &spans).await?;
        }
        insert_runs(&mut tx, &runs).await?;
        ensure_runs(&mut tx, &runs, &spans).await?;
        insert_spans(&mut tx, &spans).await?;
        tx.commit()
            .await
            .map_err(|e| map_sql_err("trace.write.commit", &e).into())
    }
}

/// Why a write of traces did not happen.
#[derive(Debug)]
enum Unwritten {
    /// Another process holds the SQLite file's write lock: nothing was done, and the rows wait.
    Locked(BlokError),
    /// The rows are gone.
    Lost(BlokError),
}

impl From<BlokError> for Unwritten {
    fn from(err: BlokError) -> Self {
        Self::Lost(err)
    }
}

impl From<Unwritten> for BlokError {
    fn from(why: Unwritten) -> Self {
        match why {
            Unwritten::Locked(err) | Unwritten::Lost(err) => err,
        }
    }
}

/// The runs of a batch to number and tag; one saved twice comes once.
fn labelled(rows: &[TraceRow]) -> Vec<Labelled> {
    let mut seen = std::collections::HashSet::new();
    let of = |row: &TraceRow| match row {
        TraceRow::Run(run) => Some(Labelled::of(run, false)),
        TraceRow::Whole(whole) => Some(Labelled::of(&whole.run, true)),
        TraceRow::Span { .. } => None,
    };
    let runs = rows.iter().filter(|row| match row {
        TraceRow::Run(run) => seen.insert(run.run_id.clone()),
        _ => true,
    });
    runs.filter_map(of).collect()
}

/// A whole run as [`insert_whole`] reads it back in SQL.
#[derive(Debug, serde::Serialize)]
struct WholeRun {
    run: TraceRun,
    /// Each span and when it was recorded, in order.
    spans: Vec<(StoredSpan, u64)>,
}

/// A span as its column holds it: the span's own JSON, and what is kept of its values as text,
/// sealed when the journal is.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct StoredSpan {
    #[serde(flatten)]
    span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    values: Option<String>,
}

impl WholeRun {
    fn apart(self) -> Vec<TraceRow> {
        let run_id = self.run.run_id.clone();
        let spans = self.spans.into_iter().filter_map(|(span, recorded_at_ms)| {
            Some(TraceRow::Span {
                run_id: run_id.clone(),
                span_json: serde_json::to_string(&span).ok()?,
                recorded_at_ms,
            })
        });
        let mut rows: Vec<TraceRow> = spans.collect();
        rows.insert(0, TraceRow::Run(self.run));
        rows
    }
}

/// Writes whole runs in one statement, prepared once whatever the batch's size. Their ids are new,
/// so their spans are numbered here, with no lock and no look at the ones already there.
async fn insert_whole(conn: &mut AnyConnection, batch: &[String]) -> Result<(), BlokError> {
    let fail = |e: sqlx::Error| map_sql_err("trace.save_whole", &e);
    let mut tx = conn.begin().await.map_err(fail)?;
    // As in `begin_write`: a crash may lose the last few ms of traces, never corrupt anything.
    sqlx::query("SET LOCAL synchronous_commit = off")
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    sqlx::query(INSERT_WHOLE_SQL)
        .bind(format!("[{}]", batch.join(",")))
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(fail)
}

/// `->` on a `json` value gives its text as it was sent, so a span is stored as serialized.
const INSERT_WHOLE_SQL: &str = r#"
    WITH batch AS MATERIALIZED (
        SELECT r.*, item.value -> 'spans' AS spans
        FROM json_array_elements($1::text::json) AS item(value),
             json_to_record(item.value -> 'run') AS r(
                "runId" text, "workflowId" text, "ok" boolean, "errorCode" text,
                "durationMs" double precision, "startedAtMs" bigint, "traceId" text,
                "parentSpanId" text, "startedBy" text, "subject" text)
    ), runs AS (
        INSERT INTO blok_trace_runs
            (run_id, workflow_id, ok, error_code, duration_ms, started_at_ms, trace_id,
             parent_span_id, started_by, subject)
        SELECT "runId", "workflowId", "ok"::int, "errorCode", "durationMs", "startedAtMs",
               "traceId", "parentSpanId", "startedBy", "subject"
        FROM batch
        ON CONFLICT (run_id) DO NOTHING
    )
    INSERT INTO blok_trace_spans (run_id, seq, span_json, recorded_at_ms)
    SELECT "runId", span.seq, (span.value -> 0)::text, (span.value ->> 1)::bigint
    FROM batch, json_array_elements(spans) WITH ORDINALITY AS span(value, seq)
    ON CONFLICT (run_id, seq) DO NOTHING"#;

/// A span to write: its run, its JSON and when it was recorded.
type SpanRow<'a> = (&'a str, &'a str, u64);

/// A batch's runs and spans. A run saved twice keeps its last save, since one statement cannot
/// update a row twice, but the trace of its first (CLOUD-15); spans keep the order they were
/// saved in.
fn split(rows: &[TraceRow]) -> (Vec<TraceRun>, Vec<SpanRow<'_>>) {
    let mut runs: Vec<TraceRun> = Vec::new();
    let mut places: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut spans = Vec::new();
    for row in rows {
        match row {
            TraceRow::Run(run) => {
                let place = places.get(run.run_id.as_str());
                if let Some(saved) = place.and_then(|at| runs.get_mut(*at)) {
                    let trace_id = saved.trace_id.take().or_else(|| run.trace_id.clone());
                    let parent = saved.parent_span_id.take();
                    *saved = run.clone();
                    saved.trace_id = trace_id;
                    saved.parent_span_id = parent.or_else(|| run.parent_span_id.clone());
                } else {
                    places.insert(&run.run_id, runs.len());
                    runs.push(run.clone());
                }
            }
            // `take_whole` took them all.
            TraceRow::Whole(_) => {}
            TraceRow::Span {
                run_id,
                span_json,
                recorded_at_ms,
            } => spans.push((run_id.as_str(), span_json.as_str(), *recorded_at_ms)),
        }
    }
    (runs, spans)
}

/// `($1, $2), ($3, $4)`: `rows` tuples of `width` parameters each.
pub(crate) fn placeholders(rows: usize, width: usize) -> String {
    let tuple = |row: usize| {
        let params: Vec<String> = (1..=width)
            .map(|col| format!("${}", row * width + col))
            .collect();
        format!("({})", params.join(", "))
    };
    (0..rows).map(tuple).collect::<Vec<_>>().join(", ")
}

/// Locks the runs whose spans the batch numbers, so no other writer numbers them at the same time.
/// Every writer takes its locks in one order, so two of them cannot deadlock.
async fn lock_runs(conn: &mut AnyConnection, spans: &[SpanRow<'_>]) -> Result<(), BlokError> {
    let mut run_ids: Vec<&str> = spans.iter().map(|span| span.0).collect();
    run_ids.sort_unstable();
    run_ids.dedup();
    if run_ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "SELECT pg_advisory_xact_lock(hashtext(v.column1), 102)
         FROM (VALUES {}) AS v ORDER BY hashtext(v.column1)",
        placeholders(run_ids.len(), 1)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for run_id in run_ids {
        query = query.bind(run_id);
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("trace.save_span.lock", &e))?;
    Ok(())
}

async fn insert_runs(conn: &mut AnyConnection, runs: &[TraceRun]) -> Result<(), BlokError> {
    if runs.is_empty() {
        return Ok(());
    }
    // A resumed run keeps the trace of its first execution (CLOUD-15).
    let sql = format!(
        "INSERT INTO blok_trace_runs
            (run_id, workflow_id, ok, error_code, duration_ms, started_at_ms, trace_id,
             parent_span_id, started_by, subject, durable)
         SELECT v.*, (SELECT 1 FROM blok_runs j WHERE j.run_id = v.column1)
         FROM (VALUES {}) AS v WHERE true
         ON CONFLICT (run_id) DO UPDATE SET
            workflow_id = EXCLUDED.workflow_id,
            ok = EXCLUDED.ok,
            error_code = EXCLUDED.error_code,
            duration_ms = EXCLUDED.duration_ms,
            trace_id = COALESCE(blok_trace_runs.trace_id, EXCLUDED.trace_id),
            parent_span_id = COALESCE(blok_trace_runs.parent_span_id, EXCLUDED.parent_span_id),
            started_by = COALESCE(EXCLUDED.started_by, blok_trace_runs.started_by),
            subject = COALESCE(EXCLUDED.subject, blok_trace_runs.subject),
            durable = EXCLUDED.durable",
        placeholders(runs.len(), 10)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for run in runs {
        query = query
            .bind(&run.run_id)
            .bind(&run.workflow_id)
            .bind(i64::from(run.ok))
            .bind(run.error_code.as_deref())
            .bind(run.duration_ms)
            .bind(to_i64(run.started_at_ms))
            .bind(run.trace_id.as_deref())
            .bind(run.parent_span_id.as_deref())
            .bind(run.facts.started_by.as_deref())
            .bind(run.facts.subject.as_deref());
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("trace.save_run", &e))?;
    Ok(())
}

/// Numbers each run's spans after the ones it has, in the order they were saved: one statement for
/// the batch, where a statement per span cost a round trip each.
/// A run row for each span whose run is not in this batch (ADR 0029): retention ages spans by
/// their run's row, so spans whose run row was lost (a failed batch, a full queue) would never be
/// deleted. A row already there wins (`DO NOTHING`); the run's own row, if it comes, replaces the
/// empty workflow id.
async fn ensure_runs(
    conn: &mut AnyConnection,
    runs: &[TraceRun],
    spans: &[SpanRow<'_>],
) -> Result<(), BlokError> {
    let mut seen: std::collections::HashSet<&str> =
        runs.iter().map(|run| run.run_id.as_str()).collect();
    let missing: Vec<(&str, u64)> = spans
        .iter()
        .filter(|span| seen.insert(span.0))
        .map(|span| (span.0, span.2))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // `WHERE true`: SQLite reads `ON CONFLICT` after a bare `SELECT ... FROM` as a join clause.
    let sql = format!(
        "INSERT INTO blok_trace_runs
            (run_id, workflow_id, ok, error_code, duration_ms, started_at_ms)
         SELECT v.column1, '', 0, NULL, 0, v.column2 FROM (VALUES {}) AS v WHERE true
         ON CONFLICT (run_id) DO NOTHING",
        placeholders(missing.len(), 2)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for (run_id, recorded_at_ms) in missing {
        query = query.bind(run_id).bind(to_i64(recorded_at_ms));
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("trace.save_span.run", &e))?;
    Ok(())
}

async fn insert_spans(conn: &mut AnyConnection, spans: &[SpanRow<'_>]) -> Result<(), BlokError> {
    if spans.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "INSERT INTO blok_trace_spans (run_id, seq, span_json, recorded_at_ms)
         SELECT v.column2,
                COALESCE((SELECT MAX(s.seq) FROM blok_trace_spans s WHERE s.run_id = v.column2), 0)
                    + ROW_NUMBER() OVER (PARTITION BY v.column2 ORDER BY v.column1),
                v.column3,
                v.column4
         FROM (VALUES {}) AS v",
        placeholders(spans.len(), 4)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for (ord, (run_id, span_json, recorded_at_ms)) in spans.iter().enumerate() {
        query = query
            .bind(i64::try_from(ord).unwrap_or(i64::MAX))
            .bind(*run_id)
            .bind(*span_json)
            .bind(to_i64(*recorded_at_ms));
    }
    query
        .execute(&mut *conn)
        .await
        .map_err(|e| map_sql_err("trace.save_span.insert", &e))?;
    Ok(())
}

#[async_trait]
impl TraceStore for SqlStore {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
        self.count_run(run, false);
        self.queue_trace(TraceRow::Run(self.shown_run(run.clone())));
        Ok(())
    }

    async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError> {
        let span_json = serde_json::to_string(&self.stored_span(span.clone()))
            .map_err(|e| map_json_err("trace.save_span", &e))?;
        self.queue_trace(TraceRow::Span {
            run_id: span.run_id.clone(),
            span_json,
            recorded_at_ms: span.recorded_at_ms,
        });
        Ok(())
    }

    async fn save_whole_run(&self, run: TraceRun, spans: Vec<TraceSpan>) -> Result<(), BlokError> {
        if !self.traces.keeps(&run) {
            self.traces.left_out_total.fetch_add(1, Ordering::Relaxed);
            self.count_run(&run, true);
            return Ok(());
        }
        self.count_run(&run, false);
        let spans = spans
            .into_iter()
            .map(|saved| {
                let at = saved.recorded_at_ms;
                (self.stored_span(saved), at)
            })
            .collect();
        let run = self.shown_run(run);
        self.queue_trace(TraceRow::Whole(Box::new(WholeRun { run, spans })));
        Ok(())
    }

    async fn flush(&self) -> Result<(), BlokError> {
        let _writer = self.traces.writer.lock().await;
        let counted = self.write_counts().await;
        let written = self
            .write_rows()
            .await
            .map_err(BlokError::from)
            .and(counted);
        // Taken also when this write failed: a database that is back must not answer with it.
        let earlier = lock(&self.traces.failed).take();
        written.and(earlier.map_or(Ok(()), Err))
    }

    async fn query_runs(&self, query: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
        self.flush().await?;
        let has_wf = i64::from(query.workflow_id.is_some());
        let wf_val = query.workflow_id.as_deref().unwrap_or("");
        let has_ok = i64::from(query.ok.is_some());
        let ok_val = i64::from(query.ok.unwrap_or(false));
        let has_id = i64::from(query.run_id.is_some());
        let id_val = query.run_id.as_deref().unwrap_or("");
        let has_trace = i64::from(query.trace_id.is_some());
        let trace_val = query.trace_id.as_deref().unwrap_or("");
        let limit = if query.limit > 0 {
            i64::from(query.limit)
        } else {
            10_000
        };

        let rows = sqlx::query(
            "SELECT run_id, workflow_id, ok, error_code, duration_ms, started_at_ms, trace_id,
                    parent_span_id, started_by, subject
             FROM blok_trace_runs
             WHERE ($1 = 0 OR workflow_id = $2)
               AND ($3 = 0 OR ok = $4)
               AND ($5 = 0 OR run_id = $6)
               AND ($7 = 0 OR trace_id = $8)
             ORDER BY started_at_ms DESC, run_id DESC
             LIMIT $9",
        )
        .bind(has_wf)
        .bind(wf_val)
        .bind(has_ok)
        .bind(ok_val)
        .bind(has_id)
        .bind(id_val)
        .bind(has_trace)
        .bind(trace_val)
        .bind(limit)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("trace.query_runs", &e))?;
        rows.iter().map(trace_run).collect()
    }

    async fn get_spans(&self, run_id: &str) -> Result<Vec<TraceSpan>, BlokError> {
        self.flush().await?;
        let rows = sqlx::query(
            "SELECT run_id, span_json, recorded_at_ms
             FROM blok_trace_spans WHERE run_id = $1 ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("trace.get_spans", &e))?;

        rows.iter()
            .filter_map(|row| span_of(row).transpose())
            .map(|found| {
                let (mut saved, values) = found?;
                // Sealed under a key this process lacks, or written by another BLOK: not kept.
                saved.values = values
                    .and_then(|text| {
                        opened(self.seal(), &values_of(run_id, &saved.span), text).ok()
                    })
                    .and_then(|text| serde_json::from_str(&text).ok());
                Ok(saved)
            })
            .collect()
    }

    async fn search_runs(&self, search: &RunSearch) -> Result<RunPage, BlokError> {
        self.flush().await?;
        self.runs_found(search).await
    }

    async fn count_runs(&self, search: &RunSearch) -> Result<BTreeMap<RunState, u64>, BlokError> {
        self.flush().await?;
        self.runs_counted(search).await
    }

    async fn run_paths(
        &self,
        runs: &[RunRow],
    ) -> Result<BTreeMap<String, Vec<PathStep>>, BlokError> {
        self.paths(runs).await
    }

    async fn delete_runs(&self, run_ids: &[String], now_ms: u64) -> Result<DeletedRuns, BlokError> {
        // What is still queued of them would come back after.
        self.flush().await?;
        self.runs_deleted(run_ids, now_ms).await
    }

    async fn save_external_spans(&self, spans: &[ExternalSpan]) -> Result<(), BlokError> {
        crate::outside_spans::insert(self, spans).await
    }

    async fn external_spans(
        &self,
        trace_id: &str,
        limit: u32,
    ) -> Result<Vec<ExternalSpan>, BlokError> {
        crate::outside_spans::list(self, trace_id, limit).await
    }
}

fn stored(row: &sqlx::any::AnyRow) -> Result<Option<StoredSpan>, BlokError> {
    let json: String = row
        .try_get("span_json")
        .map_err(|e| map_sql_err("trace.get_spans.json", &e))?;
    if is_too_large(&json) {
        return Ok(None);
    }
    let read = serde_json::from_str(&json).map_err(|e| map_json_err("trace.get_spans", &e))?;
    Ok(Some(read))
}

/// Whether the connection of a process that looks left this value out for its size.
pub(crate) fn is_too_large(json: &str) -> bool {
    json.trim_matches('"') == TOO_LARGE_VALUE
}

/// A stored span, and the text of its values as they are kept, sealed when the journal is;
/// `None` for one too large to look at.
pub(crate) fn span_of(
    row: &sqlx::any::AnyRow,
) -> Result<Option<(TraceSpan, Option<String>)>, BlokError> {
    let col = |e: sqlx::Error| map_sql_err("trace.get_spans.row", &e);
    let Some(StoredSpan { span, values }) = stored(row)? else {
        return Ok(None);
    };
    let saved = TraceSpan {
        run_id: row.try_get("run_id").map_err(col)?,
        span,
        values: None,
        recorded_at_ms: from_i64(row.try_get("recorded_at_ms").map_err(col)?),
    };
    Ok(Some((saved, values)))
}

pub(crate) fn trace_run(r: &sqlx::any::AnyRow) -> Result<TraceRun, BlokError> {
    let col = |e: sqlx::Error| map_sql_err("trace.query_runs.row", &e);
    let ok_int: i64 = r.try_get("ok").map_err(col)?;
    Ok(TraceRun {
        run_id: r.try_get("run_id").map_err(col)?,
        workflow_id: r.try_get("workflow_id").map_err(col)?,
        ok: ok_int != 0,
        error_code: r.try_get("error_code").map_err(col)?,
        duration_ms: r.try_get("duration_ms").map_err(col)?,
        started_at_ms: from_i64(r.try_get("started_at_ms").map_err(col)?),
        trace_id: r.try_get("trace_id").map_err(col)?,
        parent_span_id: r.try_get("parent_span_id").map_err(col)?,
        facts: RunFacts {
            started_by: r.try_get("started_by").map_err(col)?,
            subject: r.try_get("subject").map_err(col)?,
            ..RunFacts::default()
        },
    })
}

/// The trace writer since boot, for `/metrics` (ADR 0031).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TraceWriterStats {
    /// Rows waiting for the background writer now.
    pub queued: u64,
    pub written_total: u64,
    /// Rows refused because `MAX_QUEUED` rows were already waiting.
    pub dropped_total: u64,
    /// Rows lost with a write that failed.
    pub failed_total: u64,
    /// Plain runs left out because the second had its share ([`SqlStore::keep_plain_runs`]).
    pub left_out_total: u64,
}

/// The Postgres pool now: connections open, idle among them, and the most it may open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolStats {
    pub size: u32,
    pub idle: u32,
    pub max: u32,
}

/// Unfinished durable runs of one workflow in one status (`running` or `waiting`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunGauge {
    pub workflow_id: String,
    pub status: String,
    pub count: u64,
    /// Claimable now: their next attempt is due and no live process holds their lease.
    pub due: u64,
    /// Held by a process whose lease ran out: it stopped renewing (it crashed or hangs).
    pub orphaned: u64,
    /// On a retry: their attempt counter passed the first.
    pub retrying: u64,
    /// When the oldest of them started.
    pub oldest_created_at_ms: Option<u64>,
    /// The earliest `next_at_ms` among the due ones: how far behind the claimers are.
    pub oldest_due_at_ms: Option<u64>,
}

/// One row per workflow and status; reads only the unfinished runs the claim index covers.
const RUN_GAUGES_SQL: &str = "SELECT workflow_id, status, COUNT(*) AS n,
        SUM(CASE WHEN next_at_ms <= $1 AND (lease_until_ms IS NULL OR lease_until_ms <= $1)
            THEN 1 ELSE 0 END) AS due,
        SUM(CASE WHEN owner IS NOT NULL AND lease_until_ms <= $1 THEN 1 ELSE 0 END) AS orphaned,
        SUM(CASE WHEN attempt > 1 THEN 1 ELSE 0 END) AS retrying,
        MIN(created_at_ms) AS oldest,
        MIN(CASE WHEN next_at_ms <= $1 AND (lease_until_ms IS NULL OR lease_until_ms <= $1)
            THEN next_at_ms END) AS oldest_due
     FROM blok_runs WHERE status IN ('running', 'waiting')
     GROUP BY workflow_id, status";

impl SqlStore {
    pub fn trace_writer_stats(&self) -> TraceWriterStats {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        TraceWriterStats {
            queued: lock(&self.traces.rows).len() as u64,
            written_total: load(&self.traces.written_total),
            dropped_total: load(&self.traces.dropped_total),
            failed_total: load(&self.traces.failed_total),
            left_out_total: load(&self.traces.left_out_total),
        }
    }

    /// The read-write Postgres pools' state, BLOK's own and the nodes' together; `None` on SQLite,
    /// which lends its one connection in turn.
    pub fn pool_stats(&self) -> Option<PoolStats> {
        let stats = |db: &crate::store::Db| match db {
            crate::store::Db::Pool(pool) => Some(PoolStats {
                size: pool.size(),
                idle: u32::try_from(pool.num_idle()).unwrap_or(u32::MAX),
                max: pool.options().get_max_connections(),
            }),
            crate::store::Db::Sqlite(_) => None,
        };
        let host = stats(&self.db)?;
        let Some(app) = self.app.as_ref().and_then(stats) else {
            return Some(host);
        };
        Some(PoolStats {
            size: host.size + app.size,
            idle: host.idle.saturating_add(app.idle),
            max: host.max + app.max,
        })
    }

    /// `SELECT 1` on a connection of the store, for `/ready`.
    pub async fn ping(&self) -> Result<(), BlokError> {
        sqlx::query("SELECT 1")
            .execute(&mut *self.conn().await?)
            .await
            .map(|_| ())
            .map_err(|e| map_sql_err("ping", &e))
    }

    /// The unfinished durable runs at `now_ms`, for `/metrics`.
    pub async fn run_gauges(&self, now_ms: u64) -> Result<Vec<RunGauge>, BlokError> {
        let rows = sqlx::query(RUN_GAUGES_SQL)
            .bind(to_i64(now_ms))
            .fetch_all(&mut *self.conn().await?)
            .await
            .map_err(|e| map_sql_err("run_gauges", &e))?;
        rows.iter().map(run_gauge).collect()
    }
}

fn run_gauge(row: &sqlx::any::AnyRow) -> Result<RunGauge, BlokError> {
    let int = |col: &str| -> Result<Option<i64>, BlokError> {
        row.try_get(col)
            .map_err(|e| map_sql_err("run_gauges.row", &e))
    };
    let count = |col: &str| int(col).map(|v| from_i64(v.unwrap_or(0)));
    Ok(RunGauge {
        workflow_id: row
            .try_get("workflow_id")
            .map_err(|e| map_sql_err("run_gauges.workflow", &e))?,
        status: row
            .try_get("status")
            .map_err(|e| map_sql_err("run_gauges.status", &e))?,
        count: count("n")?,
        due: count("due")?,
        orphaned: count("orphaned")?,
        retrying: count("retrying")?,
        oldest_created_at_ms: int("oldest")?.map(from_i64),
        oldest_due_at_ms: int("oldest_due")?.map(from_i64),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use blok_domain::{Span, UnitKind};
    use blok_engine::{
        DURATION_BOUNDS_MS, TraceQuery, TraceRun, TraceSpan, TraceStore, duration_bucket,
    };
    use sqlx::{Connection, Row};

    use super::{COUNTS_EVERY, to_i64};
    use crate::SqlStore;
    use crate::run_counts::{LEFT_OUT_KEY, WINDOW_MS};

    fn span(run_id: &str, id: &str) -> TraceSpan {
        TraceSpan {
            run_id: run_id.to_owned(),
            span: Span {
                id: id.to_owned(),
                kind: UnitKind::Node,
                parent: None,
                key: None,
                ms: 0.1,
                attempts: 1,
                ok: true,
                error: None,
                path: None,
                within: None,
                branch: None,
            },
            recorded_at_ms: 1,
            values: None,
        }
    }

    #[tokio::test]
    async fn queued_spans_reach_the_file_without_a_read_in_order() {
        let path = std::env::temp_dir().join(format!("blok-trace-q-{}.sqlite", std::process::id()));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let store = SqlStore::connect(&url).await.unwrap();
        for id in ["a", "b", "c"] {
            store.save_span(&span("run_q", id)).await.unwrap();
        }
        // Another store on the same file: only the background write can put the rows there.
        let other = SqlStore::connect(&url).await.unwrap();
        let mut ids = Vec::new();
        for _ in 0..200 {
            ids = other
                .get_spans("run_q")
                .await
                .unwrap()
                .into_iter()
                .map(|s| s.span.id)
                .collect();
            if ids.len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(ids, ["a", "b", "c"]);
        other.close().await;
        store.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    fn plain(run_id: &str, at_ms: u64) -> TraceRun {
        TraceRun {
            run_id: run_id.to_owned(),
            workflow_id: "workflows/read@1".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 1.0,
            started_at_ms: at_ms,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        }
    }

    #[tokio::test]
    async fn past_its_share_of_a_second_only_plain_runs_lose_their_trace() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.keep_plain_runs(2);
        let mut failed = plain("failed", 5_300);
        failed.ok = false;
        let mut slow = plain("slow", 5_400);
        slow.duration_ms = 1_000.0;
        let mut child = plain("child", 5_500);
        child.parent_span_id = Some("00f067aa0ba902b7".to_owned());
        let runs = [
            plain("one", 5_000),
            plain("two", 5_100),
            plain("three", 5_200),
            failed,
            slow,
            child,
            plain("next_second", 6_000),
        ];
        for run in runs {
            let spans = vec![span(&run.run_id, "step")];
            store.save_whole_run(run, spans).await.unwrap();
        }
        let kept = store.query_runs(&TraceQuery::default()).await.unwrap();
        let kept: Vec<&str> = kept.iter().rev().map(|r| r.run_id.as_str()).collect();
        assert_eq!(
            kept,
            ["one", "two", "failed", "slow", "child", "next_second"]
        );
        assert_eq!(store.trace_writer_stats().left_out_total, 1);
        assert_eq!(store.get_spans("slow").await.unwrap().len(), 1);
        assert_eq!(store.get_spans("three").await.unwrap(), []);
    }

    /// BLOK-384: a route polled all the time leaves the second's places to the others.
    #[tokio::test]
    async fn one_busy_workflow_takes_only_its_share_of_the_plain_runs() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.keep_plain_runs(400);
        let save = async |workflow: &str, i: u64| {
            let run = TraceRun {
                workflow_id: workflow.to_owned(),
                ..plain(&format!("{workflow}:{i}"), 5_000 + i)
            };
            store.save_whole_run(run, Vec::new()).await.unwrap();
        };
        for i in 0..100 {
            save("workflows/poll@1", i).await;
        }
        save("workflows/other@1", 0).await;
        let kept = store.query_runs(&TraceQuery::default()).await.unwrap();
        let of = |workflow: &str| kept.iter().filter(|r| r.workflow_id == workflow).count();
        assert_eq!(of("workflows/poll@1"), 20);
        assert_eq!(of("workflows/other@1"), 1);
        assert_eq!(store.trace_writer_stats().left_out_total, 80);
    }

    /// The counts of `workflow`: a Postgres database is shared with the other tests.
    async fn left_out(store: &SqlStore, workflow: &str) -> Vec<(i64, i64)> {
        store.flush().await.unwrap();
        let sql = "SELECT window_start_ms, total FROM blok_counters
            WHERE counter_key = $1 ORDER BY window_start_ms";
        let rows = sqlx::query(sql)
            .bind(format!("{LEFT_OUT_KEY}{workflow}"))
            .fetch_all(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        let row = |r: &sqlx::any::AnyRow| (r.get(0), r.get(1));
        rows.iter().map(row).collect()
    }

    /// CLOUD-270: rows kept plus counts are every run, so nobody who counts them counts low.
    async fn check_left_out_counts(store: &SqlStore, workflow: &str) {
        let run = |id: &str, at_ms| TraceRun {
            workflow_id: workflow.to_owned(),
            ..plain(&format!("{workflow}:{id}"), at_ms)
        };
        let mine = TraceQuery {
            workflow_id: Some(workflow.to_owned()),
            ..TraceQuery::default()
        };
        store.keep_plain_runs(1);
        for at_ms in [1_000, WINDOW_MS + 1_000] {
            for i in 0..5 {
                let run = run(&format!("r{i}_{at_ms}"), at_ms);
                store.save_whole_run(run, Vec::new()).await.unwrap();
            }
        }
        let window = to_i64(WINDOW_MS);
        let first = left_out(store, workflow).await;
        let kept = store.query_runs(&mine).await.unwrap();
        assert_eq!(first.iter().map(|row| row.1).collect::<Vec<_>>(), [4, 4]);
        assert_eq!(kept.len(), 2);
        // A second write adds to the same rows.
        for id in ["a", "b", "c"] {
            let run = run(id, 1_500);
            store.save_whole_run(run, Vec::new()).await.unwrap();
        }
        let again = left_out(store, workflow).await;
        assert_eq!([again[0].0, again[1].0], [0, window]);
        let kept = store.query_runs(&mine).await.unwrap();
        let counted = usize::try_from(again[0].1 + again[1].1).unwrap();
        assert_eq!(kept.len() + counted, 13);
    }

    #[tokio::test]
    async fn the_runs_left_out_are_counted_by_workflow_and_window() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        check_left_out_counts(&store, "workflows/read@1").await;
    }

    #[tokio::test]
    async fn the_runs_left_out_are_counted_on_postgres() {
        let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
            return;
        };
        let store = SqlStore::connect(&dsn).await.unwrap();
        let workflow = "workflows/left-out-on-postgres@1";
        clear_left_out(&store, workflow).await;
        check_left_out_counts(&store, workflow).await;
        clear_left_out(&store, workflow).await;
    }

    async fn clear_left_out(store: &SqlStore, workflow: &str) {
        for (sql, of) in [
            (
                "DELETE FROM blok_counters WHERE counter_key = $1",
                format!("{LEFT_OUT_KEY}{workflow}"),
            ),
            (
                "DELETE FROM blok_run_durations WHERE workflow_id = $1",
                workflow.to_owned(),
            ),
            (
                "DELETE FROM blok_trace_runs WHERE workflow_id = $1",
                workflow.to_owned(),
            ),
        ] {
            let mut conn = store.conn().await.unwrap();
            sqlx::query(sql).bind(of).execute(&mut *conn).await.unwrap();
        }
    }

    /// The runs of `workflow` in each column, over every window: the ones from the start, then the
    /// parts of them (BLOK-526).
    async fn durations(store: &SqlStore, workflow: &str) -> (Vec<i64>, Vec<i64>) {
        store.flush().await.unwrap();
        let sql = "SELECT CAST(SUM(ms_1) AS BIGINT), CAST(SUM(ms_2_5) AS BIGINT),
                CAST(SUM(ms_5) AS BIGINT), CAST(SUM(ms_10) AS BIGINT),
                CAST(SUM(ms_25) AS BIGINT), CAST(SUM(ms_50) AS BIGINT),
                CAST(SUM(ms_100) AS BIGINT), CAST(SUM(ms_250) AS BIGINT),
                CAST(SUM(ms_500) AS BIGINT), CAST(SUM(ms_1000) AS BIGINT),
                CAST(SUM(ms_2500) AS BIGINT), CAST(SUM(ms_5000) AS BIGINT),
                CAST(SUM(ms_10000) AS BIGINT), CAST(SUM(ms_30000) AS BIGINT),
                CAST(SUM(ms_over) AS BIGINT),
                CAST(SUM(ms_350) AS BIGINT), CAST(SUM(ms_750) AS BIGINT),
                CAST(SUM(ms_1500) AS BIGINT), CAST(SUM(ms_2000) AS BIGINT),
                CAST(SUM(ms_3500) AS BIGINT)
            FROM blok_run_durations WHERE workflow_id = $1";
        let row = sqlx::query(sql)
            .bind(workflow)
            .fetch_one(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        let columns = |of: std::ops::Range<usize>| of.map(|i| row.get(i)).collect();
        (columns(0..15), columns(15..20))
    }

    /// BLOK-406: each bound has its own column, and a run is in one of them only, but for the
    /// parts of a wider column.
    async fn check_each_bucket(store: &SqlStore, workflow: &str) {
        for (i, bound) in DURATION_BOUNDS_MS.iter().enumerate() {
            for n in 0..=i {
                let mut run = plain(&format!("{workflow}:{i}:{n}"), 1_000);
                run.workflow_id = workflow.to_owned();
                run.duration_ms = *bound;
                store.save_whole_run(run, Vec::new()).await.unwrap();
            }
        }
        // A durable run is saved apart from its spans.
        let mut over = plain(&format!("{workflow}:over"), 1_000);
        over.workflow_id = workflow.to_owned();
        over.duration_ms = 30_000.1;
        store.save_run(&over).await.unwrap();
        // The bound at place n has n runs: 500 ms (10) also counts the 9 up to 350 ms.
        let parts = vec![9, 11, 13, 14, 16];
        let mut whole: Vec<i64> = (1..=8).collect();
        whole.extend([9 + 10, 11 + 12, 13 + 14 + 15, 16 + 17, 18, 19, 1]);
        assert_eq!(
            durations(store, workflow).await,
            (whole.clone(), parts.clone())
        );
        // Nothing is counted twice, and a later write adds to the same row.
        assert_eq!(
            durations(store, workflow).await,
            (whole.clone(), parts.clone())
        );
        over.run_id.push('2');
        store.save_run(&over).await.unwrap();
        whole[14] = 2;
        assert_eq!(durations(store, workflow).await, (whole, parts));
    }

    #[tokio::test]
    async fn a_row_an_older_blok_began_keeps_its_parts_unknown() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        sqlx::query(
            "INSERT INTO blok_run_durations (window_start_ms, workflow_id, ms_1, ms_2_5, ms_5,
                ms_10, ms_25, ms_50, ms_100, ms_250, ms_500, ms_1000, ms_2500, ms_5000, ms_10000,
                ms_30000, ms_over)
             VALUES (0, 'workflows/read@1', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0)",
        )
        .execute(&mut *store.conn().await.unwrap())
        .await
        .unwrap();
        let mut run = plain("new", 1_000);
        run.duration_ms = 1_200.0;
        store.save_whole_run(run, Vec::new()).await.unwrap();
        store.flush().await.unwrap();
        let row = sqlx::query("SELECT ms_2500, ms_1500 FROM blok_run_durations")
            .fetch_one(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        assert_eq!(row.get::<i64, _>(0), 8);
        assert_eq!(row.get::<Option<i64>, _>(1), None);
    }

    #[tokio::test]
    async fn every_run_is_counted_in_the_bucket_of_its_duration() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        check_each_bucket(&store, "workflows/read@1").await;
    }

    #[tokio::test]
    async fn every_run_is_counted_in_the_bucket_of_its_duration_on_postgres() {
        let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
            return;
        };
        let store = SqlStore::connect(&dsn).await.unwrap();
        let workflow = "workflows/buckets-on-postgres@1";
        clear_left_out(&store, workflow).await;
        check_each_bucket(&store, workflow).await;
        clear_left_out(&store, workflow).await;
    }

    /// BLOK-406: above the budget the rows kept say too much, and the buckets say what was measured.
    #[tokio::test]
    async fn above_the_budget_p95_is_right_in_the_buckets_only() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.keep_plain_runs(20);
        let workflow = "workflows/read@1";
        let mut took = Vec::new();
        for i in 0..2_000_u32 {
            let mut run = plain(&format!("r{i}"), 5_000);
            // 1 in 100 is slow, and slow runs always keep their row.
            run.duration_ms = if i % 100 == 0 {
                1_500.0
            } else {
                f64::from(i % 97) / 2.0
            };
            took.push(run.duration_ms);
            store.save_whole_run(run, Vec::new()).await.unwrap();
        }
        let p95 = |mut of: Vec<f64>| {
            of.sort_by(f64::total_cmp);
            of[(of.len() * 95).div_ceil(100) - 1]
        };
        let measured = duration_bucket(p95(took));
        let buckets = durations(&store, workflow).await;
        let mut seen = 0;
        let read = buckets.0.iter().position(|runs| {
            seen += runs;
            seen >= 1_900
        });
        assert_eq!(read, Some(measured));
        let kept = store.query_runs(&TraceQuery::default()).await.unwrap();
        let kept = p95(kept.iter().map(|run| run.duration_ms).collect());
        assert!(duration_bucket(kept) > measured, "{kept}");
    }

    #[tokio::test]
    async fn counts_reach_the_database_with_no_later_run() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.keep_plain_runs(1);
        for id in ["one", "two"] {
            let run = plain(id, 5_000);
            store.save_whole_run(run, Vec::new()).await.unwrap();
        }
        let counted = async || {
            let sql = "SELECT COUNT(*) FROM blok_run_durations";
            let mut conn = store.conn().await.unwrap();
            let row = sqlx::query(sql).fetch_one(&mut *conn).await.unwrap();
            row.get::<i64, _>(0)
        };
        assert_eq!(counted().await, 0);
        tokio::time::sleep(COUNTS_EVERY).await;
        for _ in 0..100 {
            if counted().await == 1 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the counts never reached the database");
    }

    #[tokio::test]
    async fn counts_the_database_refused_wait_for_the_next_write() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.keep_plain_runs(1);
        let save = async |id| {
            let run = plain(id, 5_000);
            store.save_whole_run(run, Vec::new()).await.unwrap();
        };
        // The one kept schedules a write, which this one leaves nothing to.
        save("one").await;
        store.flush().await.unwrap();
        save("two").await;
        save("three").await;
        let rename = async |sql: &'static str| {
            let mut conn = store.conn().await.unwrap();
            sqlx::query(sql).execute(&mut *conn).await.unwrap();
        };
        rename("ALTER TABLE blok_counters RENAME TO away").await;
        store.write_counts_behind().await;
        assert!(store.flush().await.is_err());
        // Neither failure is left for the first write that works.
        rename("ALTER TABLE away RENAME TO blok_counters").await;
        assert_eq!(left_out(&store, "workflows/read@1").await[0].1, 2);
    }

    /// Another process, as the app's own tools are in development, on the same file.
    async fn outside(url: &str) -> sqlx::AnyConnection {
        let mut conn = sqlx::AnyConnection::connect(url).await.unwrap();
        sqlx::query("PRAGMA busy_timeout = 5000")
            .execute(&mut conn)
            .await
            .unwrap();
        conn
    }

    /// BLOK-533: while another process writes all the time, every run gets its row, its span and
    /// its number.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_trace_is_lost_to_another_process_that_writes() {
        const RUNS: usize = 300;
        let dir = std::env::temp_dir().join(format!("blok-trace-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.join("dev.sqlite").display());
        let store = SqlStore::connect(&url).await.unwrap();
        let mut other = outside(&url).await;
        sqlx::query("CREATE TABLE theirs (id INTEGER PRIMARY KEY, n INTEGER)")
            .execute(&mut other)
            .await
            .unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = std::sync::Arc::clone(&stop);
        let writer = tokio::spawn(async move {
            while !stopped.load(Ordering::Relaxed) {
                sqlx::query("INSERT INTO theirs (n) VALUES (1)")
                    .execute(&mut other)
                    .await
                    .unwrap();
            }
        });
        for i in 0..RUNS {
            let id = format!("run_{i}");
            store.save_span(&span(&id, "a")).await.unwrap();
            store.save_run(&plain(&id, 5_000)).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let flushed = store.flush().await;
        stop.store(true, Ordering::Relaxed);
        writer.await.unwrap();
        flushed.unwrap();
        check_all_written(&store, RUNS).await;
        store.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn check_all_written(store: &SqlStore, runs: usize) {
        let runs = i64::try_from(runs).unwrap();
        for sql in [
            "SELECT COUNT(*) FROM blok_trace_runs",
            "SELECT COUNT(*) FROM blok_trace_spans",
            "SELECT COUNT(DISTINCT value) FROM blok_run_tags WHERE name = '#'",
        ] {
            let found: i64 = sqlx::query_scalar(sql)
                .fetch_one(&mut *store.conn().await.unwrap())
                .await
                .unwrap();
            assert_eq!(found, runs, "{sql}");
        }
        assert_eq!(store.trace_writer_stats().failed_total, 0);
    }

    /// A lock held past the wait of `busy_timeout`: the rows stay queued and are tried again by
    /// themselves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rows_wait_for_a_lock_that_outlasts_the_timeout() {
        let dir = std::env::temp_dir().join(format!("blok-trace-waits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.join("dev.sqlite").display());
        let store = SqlStore::connect(&url).await.unwrap();
        sqlx::query("PRAGMA busy_timeout = 50")
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        let mut other = outside(&url).await;
        let held = other.begin_with("BEGIN IMMEDIATE").await.unwrap();
        store.save_span(&span("run_0", "a")).await.unwrap();
        store.save_run(&plain("run_0", 5_000)).await.unwrap();
        assert!(store.flush().await.is_err());
        // The background task may be at its own try, with the rows in its hands meanwhile.
        let its_try = store.traces.writer.lock().await;
        assert_eq!(store.trace_writer_stats().queued, 2);
        drop(its_try);
        held.rollback().await.unwrap();
        let mut waited = 0;
        while store.trace_writer_stats().queued > 0 && waited < 100 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            waited += 1;
        }
        let _writer = store.traces.writer.lock().await;
        check_all_written(&store, 1).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_trace_write_is_reported_by_the_next_flush_once() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        sqlx::query("DROP TABLE blok_trace_spans")
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        store.save_span(&span("run_f", "a")).await.unwrap();
        assert!(store.flush().await.is_err());
        assert!(store.flush().await.is_ok());
    }

    #[tokio::test]
    async fn run_gauges_count_unfinished_runs_due_orphaned_and_retrying() {
        check_run_gauges(&SqlStore::in_memory_sqlite().await.unwrap()).await;
        assert_eq!(
            SqlStore::in_memory_sqlite().await.unwrap().pool_stats(),
            None,
            "SQLite has no pool"
        );
    }

    #[tokio::test]
    async fn run_gauges_on_postgres() {
        let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
            return;
        };
        let store = SqlStore::connect(&dsn).await.unwrap();
        clear_gauge_rows(&store).await;
        check_run_gauges(&store).await;
        // The orphaned rows would be claimed by the next test that recovers runs on this database.
        clear_gauge_rows(&store).await;
        let pool = store.pool_stats().unwrap();
        // The nodes' 10 connections and BLOK's own 5 (half).
        assert!(pool.size >= 1 && pool.max == 15, "{pool:?}");
    }

    async fn clear_gauge_rows(store: &SqlStore) {
        sqlx::query("DELETE FROM blok_runs WHERE workflow_id = 'gauge_wf'")
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
    }

    async fn check_run_gauges(store: &SqlStore) {
        // (id, status, owner, attempt, lease_until, next_at, created)
        let rows = [
            (
                "r1",
                "running",
                Some("p1"),
                1,
                Some(2_000),
                Some(5_000),
                100,
            ),
            ("r2", "running", Some("dead"), 2, Some(900), Some(800), 50),
            ("r3", "waiting", None, 1, None, Some(700), 300),
            ("r4", "waiting", None, 1, None, Some(9_000), 400),
            ("r5", "completed", None, 1, None, None, 10),
        ];
        for (id, status, owner, attempt, lease, next, created) in rows {
            sqlx::query(
                "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
                    updated_at_ms, owner, attempt, lease_until_ms, next_at_ms)
                 VALUES ($1, 'gauge_wf', $2, '{}', $3, $3, $4, $5, $6, $7)",
            )
            .bind(format!("gauge_{id}_{}", std::process::id()))
            .bind(status)
            .bind(i64::from(created))
            .bind(owner)
            .bind(i64::from(attempt))
            .bind(lease.map(i64::from))
            .bind(next.map(i64::from))
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        }
        let mut gauges = store.run_gauges(1_000).await.unwrap();
        gauges.retain(|g| g.workflow_id == "gauge_wf");
        gauges.sort_by(|a, b| a.status.cmp(&b.status));
        let running = &gauges[0];
        assert_eq!((running.status.as_str(), running.count), ("running", 2));
        assert_eq!((running.due, running.orphaned, running.retrying), (1, 1, 1));
        assert_eq!(running.oldest_created_at_ms, Some(50));
        assert_eq!(running.oldest_due_at_ms, Some(800));
        let waiting = &gauges[1];
        assert_eq!((waiting.count, waiting.due, waiting.orphaned), (2, 1, 0));
        assert_eq!(waiting.oldest_due_at_ms, Some(700));
        assert_eq!(gauges.len(), 2, "finished runs are not counted");
        store.ping().await.unwrap();
    }

    #[tokio::test]
    async fn the_trace_writer_counts_written_and_lost_rows() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.save_span(&span("run_s", "a")).await.unwrap();
        assert_eq!(store.trace_writer_stats().queued, 1);
        store.flush().await.unwrap();
        sqlx::query("DROP TABLE blok_trace_spans")
            .execute(&mut *store.conn().await.unwrap())
            .await
            .unwrap();
        store.save_span(&span("run_s", "b")).await.unwrap();
        assert!(store.flush().await.is_err());
        let stats = store.trace_writer_stats();
        assert_eq!(
            (stats.queued, stats.written_total, stats.failed_total),
            (0, 1, 1)
        );
    }

    /// Retention ages spans by their run's row (ADR 0029): spans whose run row was lost still get
    /// one, and a run saved later keeps its own data.
    #[tokio::test]
    async fn spans_without_their_run_row_get_one_that_retention_can_age() {
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        store.save_span(&span("run_lost", "a")).await.unwrap();
        store.flush().await.unwrap();
        let row: (String, i64) = sqlx::query_as(
            "SELECT workflow_id, started_at_ms FROM blok_trace_runs WHERE run_id = 'run_lost'",
        )
        .fetch_one(&mut *store.conn().await.unwrap())
        .await
        .unwrap();
        assert_eq!(row, (String::new(), 1));
        let run = blok_engine::TraceRun {
            run_id: "run_lost".to_owned(),
            workflow_id: "pay".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 4.0,
            started_at_ms: 1,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        store.save_run(&run).await.unwrap();
        store.save_span(&span("run_lost", "b")).await.unwrap();
        store.flush().await.unwrap();
        let runs = store.get_spans("run_lost").await.unwrap();
        assert_eq!(runs.len(), 2);
        let wf: String =
            sqlx::query_scalar("SELECT workflow_id FROM blok_trace_runs WHERE run_id = 'run_lost'")
                .fetch_one(&mut *store.conn().await.unwrap())
                .await
                .unwrap();
        assert_eq!(wf, "pay");
    }
}
