//! Counts of runs by workflow and window of ten minutes, kept whatever happens to their traces.
//!
//! - `blok_run_durations`: every run, by how long it took (BLOK-406). Above the trace budget the
//!   runs with a row in `blok_trace_runs` are mostly the slow and failed ones, so a percentile
//!   taken from those rows comes out too high; one taken from these counts is right within the
//!   width of a bucket. A column of [`INSIDE`] counts a part of the runs of the next column that
//!   is not one, so what reads the older columns alone still sees every run.
//! - `blok_counters`, under [`LEFT_OUT_KEY`]: the runs that left no row, so a count of runs adds
//!   `total` to the rows of `blok_trace_runs` (CLOUD-270).
//!
//! A run costs its request one map update. The process adds its counts to the database a few
//! seconds later, a row per workflow; replicas share the rows.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use blok_engine::{DURATION_BOUNDS_MS, TraceRun, duration_bucket, jitter_permille};
use sqlx::{AnyConnection, AssertSqlSafe, Connection};

use crate::store::{is_contended, map_sql_err, to_i64};
use crate::trace::placeholders;

pub(crate) const LEFT_OUT_KEY: &str = "blok.trace.left_out:";
pub(crate) const WINDOW_MS: u64 = 600_000;
/// The counts go after this, with retention.
const KEPT_MS: u64 = 8 * 86_400_000;
/// How long a run's count waits, so one write carries many.
pub(crate) const COUNTS_EVERY: Duration = Duration::from_secs(5);

/// How long a write goes on trying while other replicas hold its rows.
const TAKES_TURNS_FOR: Duration = Duration::from_secs(5);

const BUCKETS: usize = DURATION_BOUNDS_MS.len() + 1;
/// The bounds added after the table (BLOK-526): their runs count in the wider column too. NULL in a
/// row begun by an older BLOK, which cannot tell them apart.
const INSIDE: [f64; 5] = [350.0, 750.0, 1_500.0, 2_000.0, 3_500.0];
/// Rows per statement, well under the parameters a statement may have.
const ROWS_PER_STATEMENT: usize = 200;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Count {
    /// Runs per bucket, not cumulative.
    took: [u64; BUCKETS],
    left_out: u64,
}

/// By window start, then by workflow.
pub(crate) type Counts = BTreeMap<u64, HashMap<String, Count>>;

/// Runs counted and not in the database yet.
#[derive(Debug, Default)]
pub(crate) struct RunCounts {
    waiting: Mutex<Counts>,
    /// A write of them is on its way.
    due: AtomicBool,
}

impl RunCounts {
    /// Counts a run; true when the caller must schedule the write.
    pub(crate) fn add(&self, run: &TraceRun, left_out: bool) -> bool {
        let window = run.started_at_ms - run.started_at_ms % WINDOW_MS;
        {
            let mut waiting = self.lock();
            let of = waiting.entry(window).or_default();
            // The id is copied for a workflow's first run of the write only.
            if !of.contains_key(&run.workflow_id) {
                of.insert(run.workflow_id.clone(), Count::default());
            }
            if let Some(count) = of.get_mut(&run.workflow_id) {
                if let Some(runs) = count.took.get_mut(duration_bucket(run.duration_ms)) {
                    *runs += 1;
                }
                count.left_out += u64::from(left_out);
            }
        }
        !self.due.swap(true, Ordering::AcqRel)
    }

    /// The scheduled write begins: a run counted from now on schedules the next.
    pub(crate) fn written_next(&self) {
        self.due.store(false, Ordering::Release);
    }

    pub(crate) fn take(&self) -> Counts {
        std::mem::take(&mut *self.lock())
    }

    pub(crate) fn put_back(&self, counts: Counts) {
        let mut waiting = self.lock();
        for (window, of) in counts {
            let into = waiting.entry(window).or_default();
            for (workflow, count) in of {
                let sum = into.entry(workflow).or_default();
                sum.left_out += count.left_out;
                for (total, runs) in sum.took.iter_mut().zip(count.took) {
                    *total += runs;
                }
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Adds the counts to the database's, all or none. Replicas that stop together all add to the
/// same few rows at that moment, and none writes again after: one whose turn does not come in the
/// time its connection waits for a lock tries again for a while (BLOK-503).
pub(crate) async fn write(conn: &mut AnyConnection, counts: &Counts) -> Result<(), BlokError> {
    let started = Instant::now();
    loop {
        match write_once(conn, counts).await {
            Err(err) if is_contended(&err) && started.elapsed() < TAKES_TURNS_FOR => {
                // From 50 to 100 ms, so replicas that met once do not meet again.
                tokio::time::sleep(Duration::from_millis(jitter_permille() / 10)).await;
            }
            written => return written.map_err(|e| map_sql_err("trace.run_counts", &e)),
        }
    }
}

async fn write_once(conn: &mut AnyConnection, counts: &Counts) -> Result<(), sqlx::Error> {
    let mut rows: Vec<(u64, &str, &Count)> = counts
        .iter()
        .flat_map(|(at, of)| of.iter().map(|(id, count)| (*at, id.as_str(), count)))
        .collect();
    // One order in every replica, so two of them never deadlock.
    rows.sort_unstable_by_key(|(at, id, _)| (*at, *id));
    let mut tx = conn.begin().await?;
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        add_durations(&mut tx, chunk).await?;
    }
    rows.retain(|(_, _, count)| count.left_out > 0);
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        add_left_out(&mut tx, chunk).await?;
    }
    tx.commit().await
}

async fn add_durations(
    conn: &mut AnyConnection,
    rows: &[(u64, &str, &Count)],
) -> Result<(), sqlx::Error> {
    let columns = bucket_columns();
    let mut sums = String::new();
    for column in &columns {
        let comma = if sums.is_empty() { "" } else { ", " };
        let _ = write!(
            sums,
            "{comma}{column} = blok_run_durations.{column} + excluded.{column}"
        );
    }
    let sql = format!(
        "INSERT INTO blok_run_durations (window_start_ms, workflow_id, {}) VALUES {}
         ON CONFLICT (window_start_ms, workflow_id) DO UPDATE SET {sums}",
        columns.join(", "),
        placeholders(rows.len(), 2 + BUCKETS)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for (window, workflow, count) in rows {
        query = query.bind(to_i64(*window)).bind(*workflow);
        for runs in by_column(count.took) {
            query = query.bind(to_i64(runs));
        }
    }
    query.execute(conn).await.map(|_| ())
}

async fn add_left_out(
    conn: &mut AnyConnection,
    rows: &[(u64, &str, &Count)],
) -> Result<(), sqlx::Error> {
    let sql = format!(
        "INSERT INTO blok_counters (counter_key, window_start_ms, total, expires_at_ms) VALUES {}
         ON CONFLICT (counter_key, window_start_ms)
         DO UPDATE SET total = blok_counters.total + excluded.total",
        placeholders(rows.len(), 4)
    );
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for (window, workflow, count) in rows {
        query = query
            .bind(format!("{LEFT_OUT_KEY}{workflow}"))
            .bind(to_i64(*window))
            .bind(to_i64(count.left_out))
            .bind(to_i64(window + KEPT_MS));
    }
    query.execute(conn).await.map(|_| ())
}

/// What each column gets: a wider column also has the runs of the ones inside it.
fn by_column(took: [u64; BUCKETS]) -> [u64; BUCKETS] {
    let mut columns = took;
    let mut inside = 0;
    for (bound, runs) in DURATION_BOUNDS_MS.iter().zip(&mut columns) {
        if INSIDE.contains(bound) {
            inside += *runs;
        } else {
            *runs += std::mem::take(&mut inside);
        }
    }
    columns
}

/// The columns of `blok_run_durations`: `ms_2_5` for the bound 2.5, `ms_over` above them all.
fn bucket_columns() -> Vec<String> {
    DURATION_BOUNDS_MS
        .iter()
        .map(|bound| format!("ms_{}", bound.to_string().replace('.', "_")))
        .chain(std::iter::once("ms_over".to_owned()))
        .collect()
}
