//! The numbers of the app's runs, counted from the runs its database keeps (BLOK-558). A Studio in
//! no process of the app has nowhere else to read them, and these are whole: of every replica, of
//! the ones that are gone too, and there while the app sleeps. A query that asks for more than runs
//! and steps is not answered here.
//!
//! Every run counts: one that left no trace is in `blok_counters` and `blok_run_durations`, by
//! windows of ten minutes, which are spread over their time. Steps are read from the traces of some
//! of the runs, taken evenly, and count for the others of their workflow.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::{BlokError, CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED, Span};
use blok_engine::{DURATION_BOUNDS_MS, SqlGateway, SqlStatement, duration_bucket};
use blok_promql::ast::{Expr, Func, Grouping, Selector};
use blok_promql::{
    Engine, Error, Labels, METRIC_NAME, MatchOp, Matcher, MemorySource, Series, SeriesSource, When,
    parse,
};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::metrics::step_name;

/// The windows of `blok_run_durations` and `blok_counters`.
const WINDOW_MS: i64 = 600_000;
const LEFT_OUT: &str = "blok.trace.left_out:";
/// Queries of one page come together, and one time for them all is one read.
const TOGETHER_MS: i64 = 5_000;
/// How long what was read answers the same question.
const HELD_MS: i64 = 10_000;
const HELD_MAX: usize = 16;
/// The most times a series has a value at; past it they are further apart.
const TIMES_MAX: i64 = 5_000;
const ROWS_MAX: usize = 20_000;
/// The runs whose steps are read, about, and the most steps.
const SAMPLE: i64 = 1_000;
const STEPS_MAX: usize = 30_000;
/// Runs are taken by the millisecond they started in, which no app chooses.
const SLOTS: i64 = 9_973;
/// The labels these series have; a query by another one is about something else.
const LABELS: [&str; 8] = [
    "service",
    "workflow",
    "status",
    "code",
    "le",
    "step",
    "node",
    METRIC_NAME,
];

/// What is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Family {
    /// `blok_workflow_runs_total`
    Runs,
    /// `blok_workflow_duration_ms`, without its sum.
    Took,
    /// `blok_step_duration_ms` and `blok_step_retries_total`.
    Steps,
}

/// When a query looks, in ms: at `from + n * every`, up to `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Times {
    from: i64,
    to: i64,
    every: i64,
    /// Nothing before it is whole: retention took some of it.
    since: i64,
}

type Row = Map<String, Value>;
/// How much was added to each series, by the time it counts from.
type Tally = BTreeMap<Labels, BTreeMap<i64, f64>>;
type Held = (Family, Times, i64, Arc<OnceCell<Arc<MemorySource>>>);

/// Answers queries from the runs the app's database keeps.
pub struct RunNumbers {
    db: Arc<dyn SqlGateway>,
    service: String,
    kept_ms: i64,
    held: Mutex<Vec<Held>>,
}

impl std::fmt::Debug for RunNumbers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunNumbers")
            .field("service", &self.service)
            .field("kept_ms", &self.kept_ms)
            .finish_non_exhaustive()
    }
}

/// An answer in the Prometheus HTTP API's shape, and since when the runs in it are all there, when
/// the query asked for before that.
#[derive(Debug)]
pub(crate) struct Counted {
    pub body: String,
    pub since_ms: Option<i64>,
}

/// Why there is no answer.
#[derive(Debug)]
pub(crate) enum NoCount {
    Query(Error),
    Database(BlokError),
}

impl From<BlokError> for NoCount {
    fn from(err: BlokError) -> Self {
        Self::Database(err)
    }
}

impl RunNumbers {
    /// `service` is the app's name, as its own metrics carry it, and `kept_ms` how long the app
    /// keeps every run.
    #[must_use]
    pub fn new(db: Arc<dyn SqlGateway>, service: &str, kept_ms: i64) -> Self {
        Self {
            db,
            service: service.to_owned(),
            kept_ms,
            held: Mutex::default(),
        }
    }

    /// The answer to `query`; `None` when it asks for something else than runs.
    pub(crate) async fn answer(
        &self,
        query: &str,
        when: When,
        now_ms: i64,
    ) -> Result<Option<Counted>, NoCount> {
        let when = match when {
            When::At(at) => When::At(at - at.rem_euclid(TOGETHER_MS)),
            range @ When::Range { .. } => range,
        };
        blok_promql::check(query, when).map_err(NoCount::Query)?;
        let expr = parse(query).map_err(NoCount::Query)?;
        let Some((families, mut times)) = reading(&expr, when) else {
            return Ok(None);
        };
        times.since = (now_ms - self.kept_ms).max(0);
        let mut read = Vec::new();
        for family in families {
            read.push(self.source(family, times, now_ms).await?);
        }
        let query = query.to_owned();
        let done = tokio::task::spawn_blocking(move || {
            let (source, engine) = (Together(read), Engine::default());
            match when {
                When::At(at) => engine.instant_query(&source, &query, at),
                When::Range {
                    start_ms,
                    end_ms,
                    step_ms,
                } => engine.range_query(&source, &query, start_ms, end_ms, step_ms),
            }
        });
        let failed = |_| BlokError::unexpected("The query failed.", "studio.metrics");
        let result = done.await.map_err(failed)?.map_err(NoCount::Query)?;
        Ok(Some(Counted {
            body: result.to_json(),
            since_ms: (times.since > times.from).then_some(times.since),
        }))
    }

    /// The series of `family`, read once for the questions that come together.
    async fn source(
        &self,
        family: Family,
        times: Times,
        now_ms: i64,
    ) -> Result<Arc<MemorySource>, BlokError> {
        let since = times.since - times.since % TOGETHER_MS;
        let times = Times { since, ..times };
        let cell = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.retain(|(_, _, at, _)| (0..HELD_MS).contains(&(now_ms - at)));
            let known = held
                .iter()
                .find(|(of, at, ..)| (*of, *at) == (family, times));
            if let Some((.., cell)) = known {
                Arc::clone(cell)
            } else {
                if held.len() >= HELD_MAX {
                    held.remove(0);
                }
                let cell = Arc::new(OnceCell::new());
                held.push((family, times, now_ms, Arc::clone(&cell)));
                cell
            }
        };
        let read = || async {
            let mut tally = Tally::new();
            match family {
                Family::Runs => self.runs(times, now_ms, &mut tally).await?,
                Family::Took => self.took(times, now_ms, &mut tally).await?,
                Family::Steps => self.steps(times, now_ms, &mut tally).await?,
            }
            Ok(Arc::new(times.source(tally)))
        };
        cell.get_or_try_init(read).await.cloned()
    }

    async fn rows(&self, sql: String, most: usize) -> Result<Vec<Row>, BlokError> {
        let one = SqlStatement {
            sql: format!("{sql} LIMIT {most}"),
            params: Vec::new(),
            expect: None,
        };
        let done = self.db.read(&[one]).await?;
        Ok(done.into_iter().flat_map(|result| result.rows).collect())
    }

    fn labels(&self, name: &str, of: &[(&str, &str)]) -> Labels {
        let own = [(METRIC_NAME, name), ("service", self.service.as_str())];
        blok_promql::labels(own.into_iter().chain(of.iter().copied()))
    }

    async fn runs(&self, times: Times, now_ms: i64, tally: &mut Tally) -> Result<(), BlokError> {
        let (after, at) = (times.after(), times.at_sql("started_at_ms"));
        let sql = format!(
            "SELECT workflow_id, ok, error_code, {at} AS n, COUNT(*) AS runs FROM blok_trace_runs
             WHERE started_at_ms > {after} AND started_at_ms <= {to}
             GROUP BY workflow_id, ok, error_code, {at}",
            to = times.to
        );
        for row in self.rows(sql, ROWS_MAX).await? {
            let code = text(&row, "error_code");
            let status = match (int(&row, "ok"), code) {
                (1, _) => "ok",
                (_, CODE_WORKFLOW_SUSPENDED) => "suspended",
                (_, CODE_RUN_CANCELLED) => "cancelled",
                _ => "error",
            };
            let workflow = text(&row, "workflow_id");
            let of = [("workflow", workflow), ("status", status), ("code", code)];
            let labels = self.labels("blok_workflow_runs_total", &of);
            add(tally, labels, int(&row, "n"), number(&row, "runs"));
        }
        for (workflow, at, runs) in self.left_out(times, now_ms).await? {
            let of = [("workflow", workflow.as_str()), ("status", "ok")];
            let labels = self.labels("blok_workflow_runs_total", &of);
            add(tally, labels, at, runs);
        }
        Ok(())
    }

    /// The runs that left no trace: all of them quick, and none failed.
    async fn left_out(
        &self,
        times: Times,
        now_ms: i64,
    ) -> Result<Vec<(String, i64, f64)>, BlokError> {
        let place = times.windows_sql();
        let sql = format!(
            "SELECT counter_key, {place} AS w, CAST(SUM(total) AS BIGINT) AS runs FROM blok_counters
             WHERE counter_key LIKE '{LEFT_OUT}%' AND {within}
             GROUP BY counter_key, {place}",
            within = times.windows_within()
        );
        let mut found = Vec::new();
        for row in self.rows(sql, ROWS_MAX).await? {
            let Some(workflow) = text(&row, "counter_key").strip_prefix(LEFT_OUT) else {
                continue;
            };
            for (at, share) in times.spread(int(&row, "w"), now_ms) {
                found.push((workflow.to_owned(), at, number(&row, "runs") * share));
            }
        }
        Ok(found)
    }

    async fn took(&self, times: Times, now_ms: i64, tally: &mut Tally) -> Result<(), BlokError> {
        let place = times.windows_sql();
        let columns: Vec<String> = DURATION_BOUNDS_MS
            .iter()
            .map(|bound| format!("ms_{}", bound.to_string().replace('.', "_")))
            .chain(["ms_over".to_owned()])
            .collect();
        let sums: Vec<String> = columns
            .iter()
            .map(|column| format!("CAST(SUM({column}) AS BIGINT) AS {column}"))
            .collect();
        let sql = format!(
            "SELECT workflow_id, {place} AS w, {sums} FROM blok_run_durations WHERE {within}
             GROUP BY workflow_id, {place}",
            sums = sums.join(", "),
            within = times.windows_within()
        );
        for row in self.rows(sql, ROWS_MAX).await? {
            let of = [("workflow", text(&row, "workflow_id"))];
            let runs: Vec<f64> = columns.iter().map(|column| number(&row, column)).collect();
            for (at, share) in times.spread(int(&row, "w"), now_ms) {
                let runs = runs.iter().map(|runs| runs * share);
                self.histogram(tally, "blok_workflow_duration_ms", &of, at, runs);
            }
        }
        Ok(())
    }

    /// Adds `runs`, by bucket, to the series of a histogram.
    fn histogram(
        &self,
        tally: &mut Tally,
        name: &str,
        of: &[(&str, &str)],
        at: i64,
        runs: impl Iterator<Item = f64>,
    ) {
        let bounds = DURATION_BOUNDS_MS.iter().map(ToString::to_string);
        let mut until = 0.0;
        for (bound, runs) in bounds.chain(["+Inf".to_owned()]).zip(runs) {
            until += runs;
            let of: Vec<_> = of.iter().copied().chain([("le", bound.as_str())]).collect();
            add(
                tally,
                self.labels(&format!("{name}_bucket"), &of),
                at,
                until,
            );
        }
        add(tally, self.labels(&format!("{name}_count"), of), at, until);
    }

    async fn steps(&self, times: Times, now_ms: i64, tally: &mut Tally) -> Result<(), BlokError> {
        let (after, to) = (times.after(), times.to);
        let sql = format!(
            "SELECT workflow_id, COUNT(*) AS runs FROM blok_trace_runs
             WHERE started_at_ms > {after} AND started_at_ms <= {to} GROUP BY workflow_id"
        );
        let mut runs: BTreeMap<String, f64> = BTreeMap::new();
        let mut traced = 0;
        for row in self.rows(sql, ROWS_MAX).await? {
            traced += int(&row, "runs");
            runs.insert(text(&row, "workflow_id").to_owned(), number(&row, "runs"));
        }
        for (workflow, _, left_out) in self.left_out(times, now_ms).await? {
            *runs.entry(workflow).or_default() += left_out;
        }
        let some = if traced > SAMPLE {
            let slots = (SLOTS * SAMPLE).div_euclid(traced) + 1;
            format!("AND r.started_at_ms % {SLOTS} < {slots}")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT r.run_id, r.workflow_id, {at} AS n, s.span_json
             FROM blok_trace_runs r JOIN blok_trace_spans s ON s.run_id = r.run_id
             WHERE r.started_at_ms > {after} AND r.started_at_ms <= {to} {some}",
            at = times.at_sql("r.started_at_ms")
        );
        let rows = self.rows(sql, STEPS_MAX).await?;
        let mut read: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for row in &rows {
            let of = read.entry(text(row, "workflow_id")).or_default();
            of.insert(text(row, "run_id"));
        }
        for row in &rows {
            let workflow = text(row, "workflow_id");
            let (all, some) = (runs.get(workflow), read.get(workflow));
            #[allow(clippy::cast_precision_loss)]
            let stands_for = all.zip(some).map_or(1.0, |(n, some)| n / some.len() as f64);
            if let Ok(span) = serde_json::from_str(text(row, "span_json")) {
                self.step(tally, &span, int(row, "n"), stands_for.max(1.0));
            }
        }
        Ok(())
    }

    /// Adds one step, as the app's own metrics record its span.
    fn step(&self, tally: &mut Tally, span: &Span, at: i64, times: f64) {
        let Some(workflow) = span.parent.as_deref() else {
            return;
        };
        let step = step_name(span.key.as_deref());
        let of = [("workflow", workflow), ("step", step), ("node", &*span.id)];
        let mut runs = [0.0; DURATION_BOUNDS_MS.len() + 1];
        if let Some(bucket) = runs.get_mut(duration_bucket(span.ms)) {
            *bucket = times;
        }
        self.histogram(tally, "blok_step_duration_ms", &of, at, runs.into_iter());
        let sum = self.labels("blok_step_duration_ms_sum", &of);
        add(tally, sum, at, span.ms * times);
        if span.attempts > 1 {
            let labels = self.labels("blok_step_retries_total", &of);
            add(tally, labels, at, f64::from(span.attempts - 1) * times);
        }
    }
}

fn add(tally: &mut Tally, labels: Labels, at: i64, many: f64) {
    if many > 0.0 {
        *tally.entry(labels).or_default().entry(at).or_default() += many;
    }
}

fn text<'a>(row: &'a Row, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn int(row: &Row, key: &str) -> i64 {
    match row.get(key) {
        Some(Value::String(text)) => text.parse().unwrap_or_default(),
        Some(value) => value.as_i64().unwrap_or_default(),
        None => 0,
    }
}

/// A count of runs is far below 2^53.
#[allow(clippy::cast_precision_loss)]
fn number(row: &Row, key: &str) -> f64 {
    int(row, key) as f64
}

impl Times {
    /// What started until here is not read.
    fn after(&self) -> i64 {
        self.from.max(self.since)
    }

    /// Which of the times first counts what happened at `ms`.
    fn place(&self, ms: i64) -> i64 {
        (ms - self.from + self.every - 1).div_euclid(self.every)
    }

    fn at_sql(&self, column: &str) -> String {
        let Self { from, every, .. } = self;
        format!("(({column} - {from} + {every} - 1) / {every})")
    }

    /// Whether a window of ten minutes is longer than the time between two values.
    fn is_fine(&self) -> bool {
        self.every < WINDOW_MS
    }

    /// Where a window counts: its start when it is spread over its time, else its place.
    fn windows_sql(&self) -> String {
        if self.is_fine() {
            return "window_start_ms".to_owned();
        }
        let middle = format!("window_start_ms + {}", WINDOW_MS / 2);
        self.at_sql(&middle)
    }

    fn windows_within(&self) -> String {
        let (after, to) = (self.after(), self.to);
        let half = WINDOW_MS / 2;
        format!("window_start_ms + {half} > {after} AND window_start_ms <= {to}")
    }

    /// The times a window counts at, and how much of it at each.
    fn spread(&self, window: i64, now_ms: i64) -> Vec<(i64, f64)> {
        let last = self.place(self.to);
        if !self.is_fine() {
            // The one under way has its middle ahead, and its runs were already.
            return vec![(window.min(last), 1.0)];
        }
        let until = (window + WINDOW_MS).min(now_ms).max(window + 1);
        #[allow(clippy::cast_precision_loss)]
        let share = |(from, to): (i64, i64)| (to - from).max(0) as f64 / (until - window) as f64;
        let first = self.place(window.max(self.after()) + 1);
        let places = first..=self.place(until).min(last);
        places
            .map(|at| {
                let ends = self.from + at * self.every;
                let starts = (ends - self.every).max(window).max(self.after());
                (at, share((starts, ends.min(until))))
            })
            .collect()
    }

    /// The counters of `tally`: at each time what happened until it, and again just after, where a
    /// range that starts there has its first value.
    fn source(&self, tally: Tally) -> MemorySource {
        let mut source = MemorySource::new();
        let (first, last) = (self.place(self.after()), self.place(self.to));
        for (labels, added) in tally {
            let mut samples = Vec::new();
            if self.since > self.from {
                samples.push((self.since, 0.0));
            }
            let mut until = 0.0;
            let mut added = added.into_iter().peekable();
            for at in first..=last {
                while let Some((_, many)) = added.next_if(|(when, _)| *when <= at) {
                    until += many;
                }
                let ms = self.from + at * self.every;
                samples.extend([(ms, until), (ms + 1, until)]);
            }
            samples.dedup_by_key(|(ms, _)| *ms);
            source.add(Series { labels, samples });
        }
        source
    }
}

/// Several sources as one: no two have the same series.
struct Together(Vec<Arc<MemorySource>>);

impl SeriesSource for Together {
    fn select(&self, matchers: &[Matcher], start: i64, end: i64) -> Result<Vec<Series>, Error> {
        let mut found = Vec::new();
        for source in &self.0 {
            found.extend(source.select(matchers, start, end)?);
        }
        Ok(found)
    }
}

/// What a query reads and when; `None` when it reads something else than what runs did in a time.
fn reading(expr: &Expr, when: When) -> Option<(BTreeSet<Family>, Times)> {
    let mut looks = Vec::new();
    looks_of(expr, &mut looks)?;
    let (start, end, step) = match when {
        When::At(at) => (at, at, 0),
        When::Range {
            start_ms,
            end_ms,
            step_ms,
        } => (start_ms, end_ms, step_ms),
    };
    let from = looks.iter().map(|look| start - look.offset - look.range);
    let to = looks.iter().map(|look| end - look.offset);
    let (from, to) = (from.min()?, to.max()?);
    let apart = looks.iter().fold(step, |every, look| {
        gcd(gcd(every, look.range), look.offset.abs())
    });
    let every = apart.max((to - from).div_euclid(TIMES_MAX)).max(1);
    let families = looks.iter().map(|look| look.family).collect();
    let times = Times {
        from,
        to,
        every,
        since: 0,
    };
    Some((families, times))
}

/// One `increase(x[range] offset ..)` of a query.
struct Look {
    family: Family,
    range: i64,
    offset: i64,
}

fn looks_of(expr: &Expr, looks: &mut Vec<Look>) -> Option<()> {
    match expr {
        Expr::Number(_) => Some(()),
        // The app's counters start at its boot, and these at nothing in particular.
        Expr::Selector(_) | Expr::Range { .. } => None,
        Expr::Neg(inner) => looks_of(inner, looks),
        Expr::Binary { lhs, rhs, .. } => {
            looks_of(lhs, looks)?;
            looks_of(rhs, looks)
        }
        Expr::Aggregate { expr, grouping, .. } => {
            if let Grouping::By(labels) = grouping {
                labels.iter().all(|one| is_ours(one)).then_some(())?;
            }
            looks_of(expr, looks)
        }
        Expr::Call { func, args } => match (func, args.as_slice()) {
            (Func::Rate | Func::Increase, [Expr::Range { selector, range_ms }]) => {
                looks.push(Look {
                    family: family_of(selector)?,
                    range: *range_ms,
                    offset: selector.offset_ms,
                });
                Some(())
            }
            (Func::HistogramQuantile, args) => args.iter().try_for_each(|arg| looks_of(arg, looks)),
            _ => None,
        },
    }
}

fn is_ours(label: &str) -> bool {
    LABELS.contains(&label)
}

fn family_of(selector: &Selector) -> Option<Family> {
    let matchers = &selector.matchers;
    matchers
        .iter()
        .all(|one| is_ours(one.name()))
        .then_some(())?;
    let mut names = matchers.iter().filter(|one| one.name() == METRIC_NAME);
    let name = names.next().filter(|one| one.op() == MatchOp::Eq);
    match name?.value() {
        "blok_workflow_runs_total" => Some(Family::Runs),
        "blok_workflow_duration_ms_bucket" | "blok_workflow_duration_ms_count" => {
            Some(Family::Took)
        }
        "blok_step_duration_ms_bucket"
        | "blok_step_duration_ms_sum"
        | "blok_step_duration_ms_count"
        | "blok_step_retries_total" => Some(Family::Steps),
        _ => None,
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Counted {
    /// The answer, saying since when it counts.
    pub(crate) fn into_json(self) -> Value {
        let mut body: Value = serde_json::from_str(&self.body).unwrap_or_default();
        if let Some(since) = self.since_ms {
            body["sinceMs"] = json!(since);
        }
        body
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use blok_store_sql::SqlStore;

    use super::*;

    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    /// On a whole hour, and on a window.
    const NOW: i64 = 1_798_372_800_000;

    async fn app(sql: &[String]) -> RunNumbers {
        let store = SqlStore::connect("sqlite::memory:").await.unwrap();
        let run = |sql: &String| SqlStatement {
            sql: sql.clone(),
            params: Vec::new(),
            expect: None,
        };
        let all: Vec<_> = sql.iter().map(run).collect();
        store.run(&all).await.unwrap();
        RunNumbers::new(Arc::new(store), "shop", 7 * DAY)
    }

    fn run(id: &str, workflow: &str, at: i64, code: Option<&str>) -> String {
        let (ok, code) = code.map_or((1, "NULL".to_owned()), |code| (0, format!("'{code}'")));
        format!(
            "INSERT INTO blok_trace_runs (run_id, workflow_id, ok, error_code, duration_ms, started_at_ms)
             VALUES ('{id}', '{workflow}', {ok}, {code}, 20, {at})"
        )
    }

    fn left_out(workflow: &str, window: i64, runs: i64) -> String {
        format!(
            "INSERT INTO blok_counters (counter_key, window_start_ms, total, expires_at_ms)
             VALUES ('{LEFT_OUT}{workflow}', {window}, {runs}, 0)"
        )
    }

    /// Each series as `labels value`, or its values, to the hundredth.
    async fn ask(app: &RunNumbers, query: &str, when: When) -> Vec<String> {
        let counted = app.answer(query, when, NOW).await.unwrap().unwrap();
        let body = counted.into_json();
        let near = |value: &Value| {
            let value: f64 = value[1].as_str().unwrap().parse().unwrap();
            format!("{}", (value * 100.0).round() / 100.0)
        };
        let result = body["data"]["result"].as_array().unwrap();
        let said = |one: &Value| {
            let values = one["values"].as_array().map_or_else(
                || near(&one["value"]),
                |all| all.iter().map(near).collect::<Vec<_>>().join(" "),
            );
            let labels = one["metric"].as_object().unwrap().values();
            let labels: Vec<_> = labels.filter_map(Value::as_str).chain([&*values]).collect();
            labels.join(" ")
        };
        result.iter().map(said).collect()
    }

    #[tokio::test]
    async fn every_run_counts_once_in_its_own_time() {
        let app = app(&[
            run("a", "pay@1", NOW - 10, None),
            run("b", "pay@1", NOW - 90 * 60_000, None),
            run("c", "pay@1", NOW - HOUR, Some("timeout")),
            run("d", "pay@1", NOW - 5, Some("workflow_suspended")),
            run("e", "mail@1", NOW - 2 * HOUR - 1, Some("run_cancelled")),
            left_out("mail@1", NOW - 30 * 60_000, 600),
        ])
        .await;
        let ended = r#"code!~"workflow_suspended|run_retrying""#;
        let all = format!("sum(increase(blok_workflow_runs_total{{{ended}}}[1h]))");
        assert_eq!(ask(&app, &all, When::At(NOW)).await, ["601"]);
        // A run that started on the hour is of the hour that ends there, and so of one only.
        let past = format!("sum(increase(blok_workflow_runs_total{{{ended}}}[1h] offset 1h))");
        assert_eq!(ask(&app, &past, When::At(NOW)).await, ["2"]);
        let by = "sum by (workflow, status) (increase(blok_workflow_runs_total[3h]))";
        let of = ask(&app, by, When::At(NOW)).await;
        let want = [
            "cancelled mail@1 1",
            "ok mail@1 600",
            "error pay@1 1",
            "ok pay@1 2",
            "suspended pay@1 1",
        ];
        assert_eq!(BTreeSet::from_iter(of), want.map(str::to_owned).into());
        let chart = When::Range {
            start_ms: NOW - 2 * HOUR,
            end_ms: NOW,
            step_ms: HOUR,
        };
        assert_eq!(ask(&app, &all, chart).await, ["1 2 601"]);
        // Closer than a window: what left no trace is spread over its ten minutes.
        let close = When::Range {
            start_ms: NOW - 30 * 60_000,
            end_ms: NOW - 18 * 60_000,
            step_ms: 4 * 60_000,
        };
        let four = "sum(increase(blok_workflow_runs_total[4m]))";
        assert_eq!(ask(&app, four, close).await, ["0 240 240 120"]);
    }

    #[tokio::test]
    async fn how_long_runs_took_is_of_all_of_them() {
        let columns = "ms_1, ms_2_5, ms_5, ms_10, ms_25, ms_50, ms_100, ms_250, ms_500, ms_1000, ms_2500, ms_5000, ms_10000, ms_30000, ms_over";
        let app = app(&[format!(
            "INSERT INTO blok_run_durations (window_start_ms, workflow_id, {columns})
             VALUES ({at}, 'pay@1', 0, 0, 0, 50, 50, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
            at = NOW - 600_000
        )])
        .await;
        let half =
            "histogram_quantile(0.5, sum by (le) (increase(blok_workflow_duration_ms_bucket[1d])))";
        assert_eq!(ask(&app, half, When::At(NOW)).await, ["10"]);
        let many = "sum(increase(blok_workflow_duration_ms_count[1d]))";
        assert_eq!(ask(&app, many, When::At(NOW)).await, ["100"]);
    }

    fn step(run: &str, seq: i64, key: &str, ms: f64, attempts: u32) -> String {
        let span = json!({
            "id": "psp/charge@1", "kind": "node", "parent": "pay@1", "key": key,
            "ms": ms, "attempts": attempts, "ok": true,
        });
        format!("INSERT INTO blok_trace_spans VALUES ('{run}', {seq}, '{span}', 0)")
    }

    #[tokio::test]
    async fn steps_count_for_the_runs_that_left_no_trace() {
        let app = app(&[
            run("a", "pay@1", NOW - 10, None),
            run("b", "pay@1", NOW - 20, None),
            left_out("pay@1", NOW - 600_000, 2),
            step("a", 1, "charge[0]", 10.0, 1),
            step("a", 2, "charge[1]", 20.0, 3),
            step("b", 1, "charge", 30.0, 1),
        ])
        .await;
        let sum = "sum by (step) (increase(blok_step_duration_ms_sum[1h]))";
        assert_eq!(ask(&app, sum, When::At(NOW)).await, ["charge 120"]);
        let many = "sum by (step) (increase(blok_step_duration_ms_count[1h]))";
        assert_eq!(ask(&app, many, When::At(NOW)).await, ["charge 6"]);
        let again = "sum(increase(blok_step_retries_total{workflow=\"pay@1\"}[1h]))";
        assert_eq!(ask(&app, again, When::At(NOW)).await, ["4"]);
    }

    /// The successes of before are gone, and the failures alone would lie.
    #[tokio::test]
    async fn nothing_counts_from_before_every_run_is_kept() {
        let app = app(&[
            run("old", "pay@1", NOW - 8 * DAY, Some("timeout")),
            run("a", "pay@1", NOW - DAY, None),
            run("b", "pay@1", NOW - 3 * DAY, Some("timeout")),
        ])
        .await;
        let all = "sum(increase(blok_workflow_runs_total[30d]))";
        assert_eq!(ask(&app, all, When::At(NOW)).await, ["2"]);
        let counted = app.answer(all, When::At(NOW), NOW).await.unwrap().unwrap();
        assert_eq!(counted.since_ms, Some(NOW - 7 * DAY));
        let chart = When::Range {
            start_ms: NOW - 30 * DAY,
            end_ms: NOW,
            step_ms: DAY,
        };
        let days = ask(&app, "sum(increase(blok_workflow_runs_total[1d]))", chart).await;
        assert_eq!(days, ["0 0 0 1 0 1 0"]);
    }

    #[tokio::test]
    async fn another_question_is_somebody_elses() {
        let app = app(&[]).await;
        for query in [
            "blok_workflow_runs_total",
            "increase(orders_paid[1h])",
            "sum by (instance) (increase(blok_workflow_runs_total[1h]))",
            "increase(blok_workflow_runs_total{instance=\"a\"}[1h])",
            "sum(increase(blok_workflow_runs_total[1h])) / sum(increase(blok_sql_duration_ms_count[1h]))",
            "irate(blok_workflow_runs_total[1h])",
            "42",
        ] {
            let answer = app.answer(query, When::At(NOW), NOW).await.unwrap();
            assert!(answer.is_none(), "{query}");
        }
        let wrong = app.answer("sum(", When::At(NOW), NOW).await;
        assert!(matches!(wrong, Err(NoCount::Query(_))));
        // Nobody ran anything: an answer all the same.
        let none = ask(
            &app,
            "increase(blok_workflow_runs_total[1h])",
            When::At(NOW),
        )
        .await;
        assert_eq!(none.len(), 0);
    }
}
