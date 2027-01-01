//! `TraceStore::search_runs` and what goes with it (BLOK-423, BLOK-435): runs found in the journal
//! and, for the ones that needed none, in the trace history.
//!
//! The two are read apart, each through an index that already has the page's order, and merged. The
//! history is only read as far back as the journal's page goes, so a database of a million durable
//! runs and no other answers as fast as one with both.

use std::collections::{BTreeMap, HashMap, HashSet};

use blok_domain::BlokError;
use blok_engine::{
    DeletedRuns, KeptWhy, OpenSteps, PathStep, RetryOf, RunFacts, RunLease, RunPage, RunRecord,
    RunRow, RunSearch, RunState, RunStatus, TraceSpan, kept_because, path_of, tag_value,
};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, AssertSqlSafe, Row};

use crate::retention::{FINISHED, RUN_TABLES, delete_run_rows};
use crate::run_labels::NUMBER;
use crate::store::{SqlStore, begin_write, from_i64, map_sql_err, to_i64};
use crate::trace::{placeholders, span_of, trace_run};

/// Most spans, and most journaled steps, read of one run to draw its path.
const PATH_ROWS: usize = 300;

/// What a list shows of a journaled run: never its input, output or steps.
const LISTED: &str = "r.run_id, r.workflow_id, r.status, r.error_text, r.wakeup_step_key, \
    r.wakeup_at_ms, r.created_at_ms, r.updated_at_ms, r.attempt, r.lease_until_ms, r.next_at_ms, \
    r.run_key, r.parent_run_id, r.retry_of, r.retried_by, r.started_by, r.subject";

const LISTED_PLAIN: &str = "t.run_id, t.workflow_id, t.ok, t.error_code, t.duration_ms, \
    t.started_at_ms, t.trace_id, t.parent_span_id, t.started_by, t.subject";

enum Arg {
    Text(String),
    Int(i64),
    Real(f64),
}

/// A statement being written, with its parameters.
#[derive(Default)]
struct Sql {
    args: Vec<Arg>,
    wheres: Vec<String>,
}

impl Sql {
    /// The placeholder of a new parameter.
    fn put(&mut self, arg: Arg) -> String {
        self.args.push(arg);
        format!("${}", self.args.len())
    }

    fn text(&mut self, value: &str) -> String {
        self.put(Arg::Text(value.to_owned()))
    }

    fn int(&mut self, value: u64) -> String {
        self.put(Arg::Int(to_i64(value)))
    }

    fn list<'a>(&mut self, values: impl IntoIterator<Item = &'a String>) -> String {
        let all: Vec<String> = values.into_iter().map(|value| self.text(value)).collect();
        all.join(", ")
    }

    fn and(&mut self, condition: String) {
        self.wheres.push(condition);
    }

    /// `column = value`, when a value is asked for.
    fn equals(&mut self, column: &str, value: Option<&String>) {
        if let Some(value) = value {
            let value = self.text(value);
            self.and(format!("{column} = {value}"));
        }
    }

    fn conditions(&self) -> String {
        self.wheres.join("\n AND ")
    }

    async fn fetch(self, conn: &mut AnyConnection, sql: String) -> Result<Vec<AnyRow>, BlokError> {
        let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
        for arg in self.args {
            query = match arg {
                Arg::Text(text) => query.bind(text),
                Arg::Int(int) => query.bind(int),
                Arg::Real(real) => query.bind(real),
            };
        }
        query.fetch_all(conn).await.map_err(|e| failed(&e))
    }
}

fn failed(err: &sqlx::Error) -> BlokError {
    map_sql_err("run_search", err)
}

/// One of the two tables runs are read from.
struct Table {
    name: &'static str,
    alias: &'static str,
    at: &'static str,
    durable: bool,
}

const JOURNAL: Table = Table {
    name: "blok_runs",
    alias: "r",
    at: "r.created_at_ms",
    durable: true,
};
const HISTORY: Table = Table {
    name: "blok_trace_runs",
    alias: "t",
    at: "t.started_at_ms",
    durable: false,
};

/// Where the rows come from (`with`, `from`), and the columns of their order.
struct Source {
    with: String,
    from: String,
    at: &'static str,
    id: String,
}

impl Table {
    /// The rows to look at: the ones a text or a tag names, through the index of tags and in its
    /// order, or the whole table. `CROSS JOIN` keeps SQLite from turning the two around.
    fn source(&self, sql: &mut Sql, search: &RunSearch) -> Source {
        let Self { name, alias, .. } = self;
        let mut source = Source {
            with: String::new(),
            from: format!("{name} {alias}"),
            at: self.at,
            id: format!("{alias}.run_id"),
        };
        let mut tags = search.tags.iter();
        if let Some(text) = &search.text {
            source.with = found_by(sql, search, text);
            source.from = format!("found f CROSS JOIN {name} {alias}");
            sql.and(format!("{alias}.run_id = f.run_id"));
        } else if let Some((tag, value)) = tags.next() {
            source.from = format!("blok_run_tags g CROSS JOIN {name} {alias}");
            source.at = "g.started_at_ms";
            "g.run_id".clone_into(&mut source.id);
            let durable = u8::from(self.durable);
            let (tag, value) = (sql.text(tag), sql.text(&tag_value(value)));
            sql.and(format!(
                "g.value = {value} AND g.name = {tag} AND g.durable = {durable}
                    AND {alias}.run_id = g.run_id"
            ));
        }
        for (tag, value) in tags {
            let (tag, value) = (sql.text(tag), sql.text(&tag_value(value)));
            sql.and(format!(
                "EXISTS (SELECT 1 FROM blok_run_tags x WHERE x.run_id = {alias}.run_id
                    AND x.name = {tag} AND x.value = {value})"
            ));
        }
        source
    }

    /// The conditions both tables take.
    fn common(&self, sql: &mut Sql, search: &RunSearch) {
        let alias = self.alias;
        if !search.run_ids.is_empty() {
            let ids = sql.list(&search.run_ids);
            sql.and(format!("{alias}.run_id IN ({ids})"));
        }
        sql.equals(&format!("{alias}.workflow_id"), search.workflow_id.as_ref());
        sql.equals(&format!("{alias}.started_by"), search.started_by.as_ref());
        if let Some(by) = &search.not_started_by {
            let by = sql.text(by);
            sql.and(format!(
                "({alias}.started_by IS NULL OR {alias}.started_by <> {by})"
            ));
        }
        sql.equals(&format!("{alias}.subject"), search.subject.as_ref());
    }

    /// The part of the time line the page is on, `oldest_ms` its end when known.
    fn page(&self, sql: &mut Sql, source: &Source, search: &RunSearch, oldest_ms: Option<u64>) {
        let Source { at, id, .. } = source;
        if let Some(since) = search.since_ms.max(oldest_ms) {
            let since = sql.int(since);
            sql.and(format!("{at} >= {since}"));
        }
        if let Some(until) = search.until_ms {
            let until = sql.int(until);
            sql.and(format!("{at} < {until}"));
        }
        let Some(after) = &search.after else {
            return;
        };
        let ms = sql.int(after.started_at_ms);
        match (after.durable, self.durable) {
            // Of one millisecond the journal's come first: all behind, or all ahead.
            (false, true) => sql.and(format!("{at} < {ms}")),
            (true, false) => sql.and(format!("{at} <= {ms}")),
            _ => {
                let run = sql.text(&after.run_id);
                sql.and(format!("{at} <= {ms} AND ({at} < {ms} OR {id} < {run})"));
            }
        }
    }
}

/// The runs a text names: by id, by number, or by the value of any tag.
fn found_by(sql: &mut Sql, search: &RunSearch, text: &str) -> String {
    let id = sql.text(text);
    let value = sql.text(&tag_value(text));
    let number = search.number().map(|number| {
        let number = sql.text(&number.to_string());
        format!(
            "UNION SELECT n.run_id FROM blok_run_tags n
             WHERE n.value = {number} AND n.name = '{NUMBER}'"
        )
    });
    format!(
        "WITH found AS MATERIALIZED (SELECT CAST({id} AS TEXT) AS run_id
            UNION SELECT v.run_id FROM blok_run_tags v
            WHERE v.value = {value} AND v.name <> '{NUMBER}' {})",
        number.unwrap_or_default()
    )
}

/// What a journaled run's state is in SQL; [`RunState::of`] says the same of a record.
fn state_is(state: RunState) -> String {
    let let_go = "r.lease_until_ms IS NULL AND r.error_text IS NOT NULL";
    match state {
        RunState::Retrying => format!("(r.status = 'running' AND {let_go})"),
        RunState::Running => format!("(r.status = 'running' AND NOT ({let_go}))"),
        other => format!("r.status = '{}'", other.as_str()),
    }
}

fn durable_conditions(sql: &mut Sql, search: &RunSearch) {
    JOURNAL.common(sql, search);
    if !search.states.is_empty() {
        let any: Vec<String> = search.states.iter().map(|state| state_is(*state)).collect();
        sql.and(format!("({})", any.join(" OR ")));
        // As the partial index says it.
        if !search.takes(RunState::Completed) {
            sql.and("r.status <> 'completed'".to_owned());
        }
    }
    sql.equals("r.parent_run_id", search.parent_run_id.as_ref());
    sql.equals("r.retry_of", search.retry_of.as_ref());
    if let Some(code) = &search.error_code {
        let start = sql.text(&format!("[{code}] ("));
        sql.and(format!(
            "SUBSTR(r.error_text, 1, LENGTH({start})) = {start}"
        ));
    }
    if let Some(least) = search.min_ms {
        let (now, least) = (sql.int(search.now_ms), sql.int(least));
        sql.and(format!(
            "(CASE WHEN r.status IN {FINISHED} THEN r.updated_at_ms ELSE {now} END)
                - r.created_at_ms >= {least}"
        ));
    }
}

/// `false` when no run without a journal can be one of those asked for.
fn plain_conditions(sql: &mut Sql, search: &RunSearch) -> bool {
    let ended =
        "(t.error_code IS NULL OR t.error_code NOT IN ('workflow_suspended', 'run_cancelled'))";
    let states: Vec<String> = search
        .states
        .iter()
        .filter_map(|state| match state {
            RunState::Completed => Some("t.ok = 1".to_owned()),
            RunState::Failed => Some(format!("(t.ok = 0 AND {ended})")),
            RunState::Waiting => Some("(t.ok = 0 AND t.error_code = 'workflow_suspended')".into()),
            RunState::Cancelled => Some("(t.ok = 0 AND t.error_code = 'run_cancelled')".into()),
            _ => None,
        })
        .collect();
    if search.only_durable() || (states.is_empty() && !search.states.is_empty()) {
        return false;
    }
    // `durable` is only set on newer rows, so the journal is asked too.
    sql.and("t.durable IS NULL AND t.workflow_id <> ''".to_owned());
    sql.and("NOT EXISTS (SELECT 1 FROM blok_runs j WHERE j.run_id = t.run_id)".to_owned());
    // Somebody trying a workflow out is no run of the app.
    sql.and("t.run_id NOT LIKE 'try!_%' ESCAPE '!'".to_owned());
    HISTORY.common(sql, search);
    if !states.is_empty() {
        sql.and(format!("({})", states.join(" OR ")));
        if !search.takes(RunState::Completed) {
            sql.and("t.ok = 0".to_owned());
        }
    }
    if search.error_code.is_some() {
        sql.equals("t.error_code", search.error_code.as_ref());
        sql.and("t.ok = 0 AND t.error_code <> 'workflow_suspended'".to_owned());
    }
    if let Some(least) = search.min_ms {
        #[allow(clippy::cast_precision_loss)]
        let took = sql.put(Arg::Real(least as f64));
        let (now, least) = (sql.int(search.now_ms), sql.int(least));
        sql.and(format!(
            "(CASE WHEN t.ok = 0 AND t.error_code = 'workflow_suspended'
                THEN {now} - t.started_at_ms >= {least} ELSE t.duration_ms >= {took} END)"
        ));
    }
    true
}

impl SqlStore {
    pub(crate) async fn runs_found(&self, search: &RunSearch) -> Result<RunPage, BlokError> {
        let mut conn = self.conn().await?;
        let limit = u64::from(search.limit.max(1));
        // One more than the page says whether there is a next one.
        let most = limit + 1;
        let mut rows = durable_page(&mut conn, search, most).await?;
        let full = rows.len() as u64 == most;
        let oldest = rows.last().map(|row| row.started_at_ms).filter(|_| full);
        rows.extend(plain_page(&mut conn, search, most, oldest).await?);
        // Stable: each part keeps the database's order of its ids.
        rows.sort_by_key(|row| (std::cmp::Reverse(row.started_at_ms), !row.durable));
        let mut page = RunPage::of(rows, search.limit.max(1));
        add_labels(&mut conn, &mut page.runs).await?;
        add_history(&mut conn, &mut page.runs).await?;
        Ok(page)
    }

    pub(crate) async fn runs_counted(
        &self,
        search: &RunSearch,
    ) -> Result<BTreeMap<RunState, u64>, BlokError> {
        let mut conn = self.conn().await?;
        let whole = RunSearch {
            after: None,
            ..search.clone()
        };
        let mut found = Vec::new();
        let mut sql = Sql::default();
        let source = JOURNAL.source(&mut sql, &whole);
        durable_conditions(&mut sql, &whole);
        JOURNAL.page(&mut sql, &source, &whole, None);
        if sql.wheres.is_empty() {
            sql.and("true".to_owned());
        }
        let state = "CASE WHEN r.status = 'running' AND r.lease_until_ms IS NULL
            AND r.error_text IS NOT NULL THEN 'retrying' ELSE r.status END";
        let text = counted(&source, state, &sql.conditions());
        found.extend(sql.fetch(&mut conn, text).await?);
        let mut sql = Sql::default();
        let source = HISTORY.source(&mut sql, &whole);
        if plain_conditions(&mut sql, &whole) {
            HISTORY.page(&mut sql, &source, &whole, None);
            let state = "CASE WHEN t.ok = 1 THEN 'completed'
                WHEN t.error_code = 'workflow_suspended' THEN 'waiting'
                WHEN t.error_code = 'run_cancelled' THEN 'cancelled' ELSE 'failed' END";
            let text = counted(&source, state, &sql.conditions());
            found.extend(sql.fetch(&mut conn, text).await?);
        }
        let mut counts = BTreeMap::new();
        for row in found {
            let state: String = row.try_get("state").map_err(|e| failed(&e))?;
            let runs: i64 = row.try_get("runs").map_err(|e| failed(&e))?;
            if let Some(state) = RunState::parse(&state) {
                *counts.entry(state).or_default() += from_i64(runs);
            }
        }
        Ok(counts)
    }

    pub(crate) async fn paths(
        &self,
        runs: &[RunRow],
    ) -> Result<BTreeMap<String, Vec<PathStep>>, BlokError> {
        if runs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut conn = self.conn().await?;
        let ids: Vec<&String> = runs.iter().map(|run| &run.id).collect();
        let mut spans: HashMap<String, Vec<TraceSpan>> = HashMap::new();
        let sql = format!(
            "SELECT run_id, span_json, recorded_at_ms FROM blok_trace_spans
             WHERE seq <= {PATH_ROWS} AND run_id IN {} ORDER BY run_id, seq",
            placeholders(1, ids.len())
        );
        for row in of_runs(&mut conn, sql, &ids).await? {
            let Some((span, _)) = span_of(&row)? else {
                continue;
            };
            spans.entry(span.run_id.clone()).or_default().push(span);
        }
        let mut open: HashMap<String, OpenSteps> = HashMap::new();
        for run in runs
            .iter()
            .filter(|run| run.durable && !run.status.has_ended())
        {
            open.insert(run.id.clone(), open_steps(&mut conn, &run.id).await?);
        }
        let path = |run: &RunRow| {
            let spans = spans.remove(&run.id).unwrap_or_default();
            let open = open.remove(&run.id).unwrap_or_default();
            (run.id.clone(), path_of(run, &spans, &open))
        };
        Ok(runs.iter().map(path).collect())
    }

    /// Deletes the runs of `run_ids` that nothing may still ask for, in one transaction.
    pub(crate) async fn runs_deleted(
        &self,
        run_ids: &[String],
        now_ms: u64,
    ) -> Result<DeletedRuns, BlokError> {
        let mut conn = self.conn().await?;
        let mut done = DeletedRuns::default();
        if run_ids.is_empty() {
            return Ok(done);
        }
        let mut tx = begin_write(&mut conn, self.is_postgres)
            .await
            .map_err(|e| failed(&e))?;
        let ids: Vec<&String> = run_ids.iter().collect();
        let list = placeholders(1, ids.len());
        // Held until the commit, so none is claimed, abandoned or run again meanwhile.
        let lock = if self.is_postgres { "FOR UPDATE" } else { "" };
        let sql = format!(
            "SELECT {LISTED} FROM blok_runs r WHERE r.run_id IN {list} ORDER BY r.run_id {lock}"
        );
        let rows = of_runs(&mut tx, sql, &ids).await?;
        let runs: Vec<RunRecord> = rows.iter().map(listed).collect::<Result<_, _>>()?;
        let parents: Vec<&String> = runs
            .iter()
            .filter_map(|r| r.parent_run_id.as_ref())
            .collect();
        let open = open_among(&mut tx, &parents).await?;
        let dead = dead_among(&mut tx, &ids).await?;
        for run in &runs {
            let parent = run
                .parent_run_id
                .as_ref()
                .is_some_and(|id| open.contains(id));
            match kept_because(run, parent, dead.contains(&run.run_id), now_ms) {
                Some(why) => done.kept.push((run.run_id.clone(), why)),
                None => done.deleted.push(run.run_id.clone()),
            }
        }
        let journaled: HashSet<&String> = runs.iter().map(|run| &run.run_id).collect();
        let sql = format!("SELECT t.run_id FROM blok_trace_runs t WHERE t.run_id IN {list}");
        let traced = id_set(&of_runs(&mut tx, sql, &ids).await?)?;
        for id in ids.iter().filter(|id| !journaled.contains(*id)) {
            if traced.contains(*id) {
                done.deleted.push((*id).clone());
            } else {
                done.kept.push(((*id).clone(), KeptWhy::NotFound));
            }
        }
        if !done.deleted.is_empty() {
            let gone: Vec<&String> = done.deleted.iter().collect();
            let sql = format!(
                "DELETE FROM blok_runs WHERE run_id IN {}",
                placeholders(1, gone.len())
            );
            of_runs(&mut tx, sql, &gone).await?;
            delete_run_rows(&mut tx, RUN_TABLES, &done.deleted).await?;
        }
        tx.commit().await.map_err(|e| failed(&e))?;
        Ok(done)
    }
}

fn counted(source: &Source, state: &str, conditions: &str) -> String {
    let Source { with, from, .. } = source;
    format!(
        "{with} SELECT s.state, COUNT(*) AS runs
         FROM (SELECT {state} AS state FROM {from} WHERE {conditions}) s GROUP BY s.state"
    )
}

/// The page's part of one table, read through an index that has its order but for the runs of one
/// millisecond, which the database sorts: the later id first, since it came later.
fn paged(source: &Source, columns: &str, conditions: &str, most: u64) -> String {
    let Source { with, from, at, id } = source;
    let conditions = if conditions.is_empty() {
        "true"
    } else {
        conditions
    };
    format!(
        "{with} SELECT {columns} FROM {from} WHERE {conditions}
         ORDER BY {at} DESC, {id} DESC LIMIT {most}"
    )
}

async fn durable_page(
    conn: &mut AnyConnection,
    search: &RunSearch,
    most: u64,
) -> Result<Vec<RunRow>, BlokError> {
    let mut sql = Sql::default();
    let source = JOURNAL.source(&mut sql, search);
    durable_conditions(&mut sql, search);
    JOURNAL.page(&mut sql, &source, search, None);
    let text = paged(&source, LISTED, &sql.conditions(), most);
    let rows = sql.fetch(conn, text).await?;
    let run = |row| listed(row).map(RunRow::durable);
    rows.iter().map(run).collect()
}

async fn plain_page(
    conn: &mut AnyConnection,
    search: &RunSearch,
    most: u64,
    oldest_ms: Option<u64>,
) -> Result<Vec<RunRow>, BlokError> {
    let mut sql = Sql::default();
    let source = HISTORY.source(&mut sql, search);
    if !plain_conditions(&mut sql, search) {
        return Ok(Vec::new());
    }
    HISTORY.page(&mut sql, &source, search, oldest_ms);
    let text = paged(&source, LISTED_PLAIN, &sql.conditions(), most);
    let rows = sql.fetch(conn, text).await?;
    let run = |row| trace_run(row).map(RunRow::plain);
    rows.iter().map(run).collect()
}

/// A statement whose parameters are run ids.
async fn of_runs(
    conn: &mut AnyConnection,
    sql: String,
    ids: &[&String],
) -> Result<Vec<AnyRow>, BlokError> {
    let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
    for id in ids {
        query = query.bind(id.as_str());
    }
    query.fetch_all(conn).await.map_err(|e| failed(&e))
}

fn id_set(rows: &[AnyRow]) -> Result<HashSet<String>, BlokError> {
    let id = |row: &AnyRow| row.try_get("run_id").map_err(|e| failed(&e));
    rows.iter().map(id).collect()
}

/// Those of `ids` still open.
async fn open_among(
    conn: &mut AnyConnection,
    ids: &[&String],
) -> Result<HashSet<String>, BlokError> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let sql = format!(
        "SELECT run_id FROM blok_runs WHERE status NOT IN {FINISHED} AND run_id IN {}",
        placeholders(1, ids.len())
    );
    id_set(&of_runs(conn, sql, ids).await?)
}

/// Those of `ids` whose queue job is among the dead letters.
async fn dead_among(
    conn: &mut AnyConnection,
    ids: &[&String],
) -> Result<HashSet<String>, BlokError> {
    let job = |id: &&String| id.strip_prefix("job:").map(str::to_owned);
    let jobs: Vec<String> = ids.iter().filter_map(job).collect();
    if jobs.is_empty() {
        return Ok(HashSet::new());
    }
    let sql = format!(
        "SELECT 'job:' || id AS run_id FROM blok_dispatch_dead WHERE id IN {}",
        placeholders(1, jobs.len())
    );
    id_set(&of_runs(conn, sql, &jobs.iter().collect::<Vec<_>>()).await?)
}

/// The number and the tags of the page's runs.
async fn add_labels(conn: &mut AnyConnection, runs: &mut [RunRow]) -> Result<(), BlokError> {
    if runs.is_empty() {
        return Ok(());
    }
    let ids: Vec<&String> = runs.iter().map(|run| &run.id).collect();
    let sql = format!(
        "SELECT run_id, name, value FROM blok_run_tags WHERE run_id IN {}",
        placeholders(1, ids.len())
    );
    let mut labels: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    for row in of_runs(conn, sql, &ids).await? {
        let text = |column: &str| row.try_get::<String, _>(column).map_err(|e| failed(&e));
        let of = labels.entry(text("run_id")?).or_default();
        of.insert(text("name")?, text("value")?);
    }
    for run in runs {
        run.facts.tags = labels.remove(&run.id).unwrap_or_default();
        let number = run.facts.tags.remove(NUMBER);
        run.number = number.and_then(|number| number.parse().ok());
    }
    Ok(())
}

/// What the history says of the page's journaled runs.
async fn add_history(conn: &mut AnyConnection, runs: &mut [RunRow]) -> Result<(), BlokError> {
    let durable = runs.iter_mut().filter(|run| run.durable);
    let mut by_id: HashMap<String, &mut RunRow> =
        durable.map(|run| (run.id.clone(), run)).collect();
    if by_id.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = by_id.keys().cloned().collect();
    let sql = format!(
        "SELECT run_id, trace_id, duration_ms FROM blok_trace_runs
         WHERE workflow_id <> '' AND run_id IN {}",
        placeholders(1, ids.len())
    );
    for row in of_runs(conn, sql, &ids.iter().collect::<Vec<_>>()).await? {
        let id: String = row.try_get("run_id").map_err(|e| failed(&e))?;
        if let Some(run) = by_id.get_mut(&id) {
            let trace_id = row.try_get("trace_id").map_err(|e| failed(&e))?;
            run.see(
                trace_id,
                row.try_get("duration_ms").map_err(|e| failed(&e))?,
            );
        }
    }
    Ok(())
}

/// The steps an open run finished and started, which its spans may not have yet.
async fn open_steps(conn: &mut AnyConnection, run_id: &str) -> Result<OpenSteps, BlokError> {
    let mut steps = OpenSteps::default();
    for (sql, into) in [
        (
            "SELECT step_key FROM blok_run_steps WHERE run_id = $1 ORDER BY at_ms, step_key",
            &mut steps.done,
        ),
        (
            "SELECT step_key FROM blok_run_events WHERE run_id = $1 AND kind = 'started'
             ORDER BY at_ms, step_key",
            &mut steps.started,
        ),
    ] {
        let sql = format!("{sql} LIMIT {PATH_ROWS}");
        *into = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(run_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| failed(&e))?;
    }
    Ok(steps)
}

/// A journaled run as [`LISTED`] reads it: without what it was given and returned.
fn listed(row: &AnyRow) -> Result<RunRecord, BlokError> {
    let text = |column: &str| -> Result<Option<String>, BlokError> {
        row.try_get(column).map_err(|e| failed(&e))
    };
    let int = |column: &str| -> Result<Option<u64>, BlokError> {
        let value: Option<i64> = row.try_get(column).map_err(|e| failed(&e))?;
        Ok(value.map(from_i64))
    };
    let status = text("status")?.unwrap_or_default();
    let status = RunStatus::parse_str(&status).ok_or_else(|| {
        BlokError::unexpected(format!("Unknown run status \"{status}\"."), "store.sql")
    })?;
    let by = text("retried_by")?;
    Ok(RunRecord {
        run_id: text("run_id")?.unwrap_or_default(),
        workflow_id: text("workflow_id")?.unwrap_or_default(),
        plan_hash: None,
        status,
        input: Value::Null,
        auth: None,
        output: None,
        error: text("error_text")?,
        wakeup_step_key: text("wakeup_step_key")?,
        wakeup_at_ms: int("wakeup_at_ms")?,
        run_key: text("run_key")?,
        parent_run_id: text("parent_run_id")?,
        retry_of: text("retry_of")?.map(|run_id| RetryOf { run_id, by }),
        abandoned: None,
        cancel: None,
        waited_ms: 0,
        created_at_ms: int("created_at_ms")?.unwrap_or_default(),
        updated_at_ms: int("updated_at_ms")?.unwrap_or_default(),
        facts: RunFacts {
            started_by: text("started_by")?,
            subject: text("subject")?,
            ..RunFacts::default()
        },
        lease: RunLease {
            attempt: int("attempt")?.unwrap_or_default(),
            lease_until_ms: int("lease_until_ms")?,
            next_at_ms: int("next_at_ms")?,
            ..RunLease::default()
        },
    })
}
