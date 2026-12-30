//! BLOK-751: a step acts outside only once all its run read before is stored, so a run that goes on
//! after a crash reads the same and goes the same way.
//!
//! Workflows are drawn at random: reads, outside effects and database writes that change what is
//! read, `if`, `each`, called workflows, `transaction` blocks, undos, waits, signals, runs started
//! again by their caller (a queue's) and runs stopped halfway. Each runs once, then once more for
//! every point where the process can die: before and after each step, and before and after each
//! outside effect. One step after the other, a run cut short must end as the whole one did and leave
//! the same behind. With branches side by side two whole runs may differ too, so there every read
//! that ended before an effect began must read the same for good. `BLOK_TEST_DRAWS` sets how many
//! workflows are drawn.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::needless_pass_by_value
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, Next, NodeContext, NodeHandler,
    RunCancel, RunJournal, RunStatus, SignalTarget, SqlGateway, SqlStatement, StepCall,
    StepFailure, StepLayer, StepOutcome,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

const TABLES: [&str; 2] = [
    "CREATE TABLE stock (run TEXT NOT NULL, id BIGINT NOT NULL, PRIMARY KEY (run, id))",
    "CREATE TABLE did (run TEXT NOT NULL, step TEXT NOT NULL, what TEXT NOT NULL,
        PRIMARY KEY (run, step, what))",
];

fn sql(text: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: text.to_owned(),
        params,
        expect: None,
    }
}

/// Where the run is, what it read and what it must keep reading.
#[derive(Default)]
struct Course {
    points: usize,
    /// The point where the process dies.
    dies_at: Option<usize>,
    /// The step before which somebody stops the run.
    stops_at: Option<String>,
    /// What this process read, or found stored.
    seen: BTreeMap<String, Value>,
    /// What was read before an effect began.
    stands: BTreeMap<String, Value>,
    broken: Vec<String>,
}

struct World {
    store: Arc<SqlStore>,
    course: Mutex<Course>,
    died: Notify,
}

impl World {
    /// A point where the process may die: then nothing after it runs.
    async fn point(&self) {
        let dies = {
            let mut course = self.course.lock().unwrap();
            course.points += 1;
            course.dies_at == Some(course.points)
        };
        if dies {
            self.died.notify_one();
            std::future::pending::<()>().await;
        }
    }

    fn acts(&self) {
        let mut course = self.course.lock().unwrap();
        let seen = course.seen.clone();
        course.stands.extend(seen);
    }

    fn read(&self, step: String, output: &Value) {
        let mut course = self.course.lock().unwrap();
        let before = course.stands.get(&step).filter(|before| *before != output);
        if let Some(before) = before.cloned() {
            let broken = format!("{step} read {before} before an effect, and {output} later");
            course.broken.push(broken);
        }
        course.seen.insert(step, output.clone());
    }
}

/// Around each step, outside the journal.
struct Around(Arc<World>);

#[async_trait]
impl StepLayer for Around {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let key = req.options.key.clone().unwrap_or_default();
        let step = match &req.options.step_key_prefix {
            Some(prefix) => format!("{prefix}:{key}"),
            None => key.clone(),
        };
        // One inside a `transaction` that did not commit goes with it, and the block runs anew.
        let reads = req.contract.id == "w/read@1" && !key.ends_with("-read");
        let stops = {
            let mut course = self.0.course.lock().unwrap();
            course.stops_at.take_if(|at| *at == key).is_some()
        };
        if stops {
            let target = SignalTarget::Run(req.options.run_id.clone().unwrap());
            let cancel = RunCancel {
                reason: "enough".to_owned(),
                by: None,
                at_ms: 1,
                undo: true,
            };
            let store = &self.0.store;
            store.cancel_run(&target, &cancel, false).await.unwrap();
        }
        self.0.point().await;
        let ran = next.run(req).await;
        if let (true, Ok(outcome)) = (reads, &ran) {
            self.0.read(step, &outcome.output);
        }
        self.0.point().await;
        ran
    }
}

struct Part(NodeContract, Arc<World>);

/// Takes the first id away, once for each step of a run however often it is asked.
fn take(run: &str, step: &str) -> Vec<SqlStatement> {
    let take =
        "DELETE FROM stock WHERE run = $1 AND id = (SELECT MIN(id) FROM stock WHERE run = $1)
        AND NOT EXISTS (SELECT 1 FROM did WHERE run = $1 AND step = $2)";
    vec![
        sql(take, vec![json!(run), json!(step)]),
        did(run, step, "take"),
    ]
}

fn did(run: &str, step: &str, what: &str) -> SqlStatement {
    let did = "INSERT INTO did (run, step, what) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
    sql(did, vec![json!(run), json!(step), json!(what)])
}

/// Puts an id nobody had, once for each step of a run.
fn give(run: &str, step: &str) -> Vec<SqlStatement> {
    let id = 100 + step.bytes().map(u64::from).sum::<u64>();
    let give = format!(
        "INSERT INTO stock (run, id) SELECT $1, {id}
         WHERE NOT EXISTS (SELECT 1 FROM did WHERE run = $1 AND step = $2)"
    );
    vec![
        sql(&give, vec![json!(run), json!(step)]),
        did(run, step, "give"),
    ]
}

#[async_trait]
impl NodeHandler for Part {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let run = ctx.run_id.clone().unwrap();
        let step = ctx.step_key.clone().unwrap();
        let ids = || async {
            let ids = "SELECT id FROM stock WHERE run = $1 ORDER BY id";
            let read = [sql(ids, vec![json!(run)])];
            let read = ctx.sql.as_ref().unwrap().read(&read).await?;
            let ids: Vec<Value> = read[0].rows.iter().map(|row| row["id"].clone()).collect();
            Ok::<_, BlokError>(ids)
        };
        let act = match self.0.id.as_str() {
            "w/read@1" => {
                let ids = ids().await?;
                return Ok(json!({ "ids": ids, "count": ids.len() }));
            }
            "w/need@1" => {
                let least = usize::try_from(input["least"].as_u64().unwrap()).unwrap();
                if ids().await?.len() < least {
                    let few = BlokError::new("few", "Few.", "w/need@1", ErrorCategory::Conflict);
                    return Err(few.with_retryable(false));
                }
                return Ok(json!({}));
            }
            "w/move@1" => {
                ctx.sql.as_ref().unwrap().run(&take(&run, &step)).await?;
                return Ok(json!({}));
            }
            "w/take@1" => take(&run, &step),
            "w/give@1" => give(&run, &step),
            _ => vec![did(&run, &step, &input["what"].to_string())],
        };
        self.1.acts();
        self.1.point().await;
        self.1.store.run(&act).await?;
        self.1.point().await;
        Ok(json!({}))
    }
}

/// Numbers that look random and are the same on every machine.
struct Draw {
    state: u64,
    steps: usize,
    beside: bool,
}

impl Draw {
    fn below(&mut self, most: usize) -> usize {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        usize::try_from(self.state >> 33).unwrap() % most
    }

    fn name(&mut self) -> String {
        self.steps += 1;
        format!("s{}", self.steps)
    }

    fn entries(&mut self, count: usize, depth: usize, reads: &mut Vec<String>) -> Vec<Value> {
        (0..count).map(|_| self.entry(depth, reads)).collect()
    }

    /// Entries that use the read `read`.
    fn uses(&mut self, read: &str, depth: usize, reads: &[String]) -> Value {
        let name = self.name();
        let at_once = if self.beside { 1 + self.below(3) } else { 1 };
        let least = 1 + self.below(3);
        match self.below(6) {
            0 => step(
                &name,
                "w/send@1",
                json!({ "what": format!("${{{read}.ids}}") }),
            ),
            1 => {
                let what = json!({ "what": "${item}" });
                let mut each = step(&name, "w/send@1", what);
                each["each"] = json!(format!("${{{read}.ids}}"));
                each["concurrency"] = json!(at_once);
                each
            }
            2 => json!({ "name": name, "node": "workflows/item@1",
                "each": format!("${{{read}.ids}}"), "concurrency": at_once }),
            3 => json!({ "fail": "enough", "if": format!("${{{read}.count}} < {least}") }),
            _ => {
                let (then, other) = (1 + self.below(2), self.below(2));
                let depth = depth.saturating_sub(1);
                let then = self.entries(then, depth, &mut reads.to_vec());
                let other = self.entries(other, depth, &mut reads.to_vec());
                json!({ "conditions": [
                    { "if": format!("${{{read}.count}} >= {least}"), "steps": then },
                    { "else": other }
                ] })
            }
        }
    }

    fn entry(&mut self, depth: usize, reads: &mut Vec<String>) -> Value {
        if !reads.is_empty() && self.below(5) < 2 {
            let read = reads[self.below(reads.len())].clone();
            return self.uses(&read, depth, reads);
        }
        let name = self.name();
        match self.below(if self.beside { 14 } else { 11 }) {
            0 | 1 => {
                let mut take = step(&name, "w/take@1", json!({}));
                take["undo"] = json!([
                    step(&format!("look-{name}"), "w/read@1", json!({})),
                    step(&format!("give-{name}"), "w/give@1", json!({})),
                ]);
                take
            }
            2 => step(&name, "w/take@1", json!({})),
            3 => step(&name, "w/move@1", json!({})),
            4 => json!({ "transaction": name, "steps": [
                step(&format!("{name}-move"), "w/move@1", json!({})),
                step(&format!("{name}-read"), "w/read@1", json!({})),
                { "conditions": [{ "if": format!("${{{name}-read.count}} >= 2"), "steps": [
                    step(&format!("{name}-more"), "w/move@1", json!({}))] }] }
            ] }),
            5 => json!({ "name": name, "node": "workflows/item@1" }),
            6 => step(&name, "w/need@1", json!({ "least": 1 + self.below(3) })),
            7 => {
                let wait = [json!({ "for": "1m" }), json!({ "event": "go" })];
                json!({ "name": name, "wait": wait[self.below(2)] })
            }
            11.. if depth > 0 => {
                let branches = (0..2 + self.below(2))
                    .map(|_| self.entry(depth - 1, &mut reads.clone()))
                    .collect::<Vec<_>>();
                json!({ "parallel": branches })
            }
            _ => {
                reads.push(name.clone());
                step(&name, "w/read@1", json!({}))
            }
        }
    }
}

/// What the issue tells: read, take what was read away, and go on by what was read.
fn plain(by: &str) -> Value {
    let mut tell = step("s3", "w/send@1", json!({ "what": "it was there" }));
    let tell = if by == "if" {
        json!({ "conditions": [{ "if": "${s1.count} >= 3", "steps": [tell] }] })
    } else {
        tell["each"] = json!("${s1.ids}");
        tell
    };
    let read = step("s1", "w/read@1", json!({}));
    json!([read, step("s2", "w/take@1", json!({})), tell])
}

fn step(name: &str, node: &str, inputs: Value) -> Value {
    json!({ "name": name, "node": node, "inputs": inputs })
}

fn workflow(steps: &Value) -> Workflow {
    let raw = json!({ "name": "drawn", "steps": steps, "result": { "ok": true } });
    serde_json::from_value(raw).unwrap()
}

/// What a run left: how it ended, what was done and what there is.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    status: RunStatus,
    did: BTreeSet<(String, String)>,
    stock: Vec<i64>,
}

struct Bench {
    engine: Engine,
    world: Arc<World>,
    clock: Arc<FixedClock>,
}

impl Bench {
    async fn new(url: &str, workflows: &[Value]) -> Self {
        let store = Arc::new(SqlStore::connect(url).await.unwrap());
        store.run(&TABLES.map(|t| sql(t, vec![]))).await.unwrap();
        let world = Arc::new(World {
            store: Arc::clone(&store),
            course: Mutex::default(),
            died: Notify::new(),
        });
        let clock = Arc::new(FixedClock::new(1_000_000));
        let part = |id: &str, effect: &str| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.effects = vec![effect.to_owned()];
            Arc::new(Part(contract, Arc::clone(&world)))
        };
        let mut take = step("t", "w/take@1", json!({}));
        take["undo"] = json!([step("give-t", "w/give@1", json!({}))]);
        let tell = step("m", "w/send@1", json!({ "what": "${r.ids}" }));
        let item = json!([step("r", "w/read@1", json!({})), take,
            { "conditions": [{ "if": "${r.count} >= 2", "steps": [tell] }] }]);
        let mut builder = EngineBuilder::new()
            .node(part("w/read@1", "db.read"))
            .node(part("w/need@1", "db.read"))
            .node(part("w/move@1", "db"))
            .node(part("w/take@1", "stock"))
            .node(part("w/give@1", "stock"))
            .node(part("w/send@1", "mail"))
            .workflow("workflows/item@1", workflow(&item))
            .outer_layer(Arc::new(Around(Arc::clone(&world))))
            .journal(Arc::<SqlStore>::clone(&store) as Arc<dyn RunJournal>)
            .sql(store as Arc<dyn SqlGateway>)
            .clock(Arc::<FixedClock>::clone(&clock) as Arc<dyn Clock>);
        for (at, steps) in workflows.iter().enumerate() {
            builder = builder.workflow(format!("workflows/w{at}@1"), workflow(steps));
        }
        Self {
            engine: builder.build().unwrap().0,
            world,
            clock,
        }
    }

    /// Runs the workflow to its end, as its caller and then the workers would, and says what it
    /// left, with the points it passed and what it read two ways.
    async fn ran(&self, at: usize, run: &str, queued: bool, course: Course) -> (Left, Course) {
        let (id, store) = (format!("workflows/w{at}@1"), &self.world.store);
        *self.world.course.lock().unwrap() = course;
        for n in 1..=3 {
            let stock = "INSERT INTO stock (run, id) VALUES ($1, $2)";
            let stock = [sql(stock, vec![json!(run), json!(n)])];
            store.run(&stock).await.unwrap();
        }
        let status = 'ended: {
            for turn in 0..60 {
                // What the last process read and no effect came after died with it.
                self.world.course.lock().unwrap().seen.clear();
                if turn == 0 || queued {
                    let options = CallOptions {
                        run_id: Some(run.to_owned()),
                        caller_retries: queued.then_some(5),
                        // Else a workflow that only reads keeps no journal.
                        run_key: (!queued).then(|| run.to_owned()),
                        ..CallOptions::default()
                    };
                    self.until_it_dies(self.engine.call_with_options(&id, json!({}), options))
                        .await;
                } else {
                    self.until_it_dies(self.engine.resume_run(run)).await;
                }
                let status = store.get_run(run).await.unwrap().unwrap().status;
                if status.has_ended() {
                    break 'ended status;
                }
                if status == RunStatus::Waiting {
                    let target = SignalTarget::Run(run.to_owned());
                    let sent = self.engine.signal(&target, "go", &json!({}), None).await;
                    sent.unwrap();
                }
                self.clock.advance_ms(3_600_000);
            }
            panic!("{run} never ended");
        };
        let rows = |text: &str| {
            let read = [sql(text, vec![json!(run)])];
            async move { store.read(&read).await.unwrap().remove(0).rows }
        };
        let did = rows("SELECT step, what FROM did WHERE run = $1").await;
        let stock = rows("SELECT id FROM stock WHERE run = $1 ORDER BY id").await;
        let text = |row: &Value, of: &str| row[of].as_str().unwrap().to_owned();
        let left = Left {
            status,
            did: (did.iter())
                .map(|row| {
                    let row = json!(row);
                    (text(&row, "step"), text(&row, "what"))
                })
                .collect(),
            stock: stock
                .iter()
                .map(|row| row["id"].as_i64().unwrap())
                .collect(),
        };
        (left, std::mem::take(&mut self.world.course.lock().unwrap()))
    }

    async fn until_it_dies(&self, run: impl Future<Output = Result<Value, BlokError>>) {
        tokio::select! {
            _ = run => {}
            () = self.world.died.notified() => {}
        }
    }
}

#[derive(Default)]
struct Found {
    runs: usize,
    ends: BTreeMap<&'static str, usize>,
    wrong: Vec<String>,
}

/// Draws `count` workflows and kills each at every point.
async fn kill_everywhere(url: &str, seed: u64, count: usize, beside: bool) -> Found {
    let mut draw = Draw {
        state: seed,
        steps: 0,
        beside,
    };
    let plain = [plain("if"), plain("each")];
    let drawn = (0..count).map(|_| {
        draw.steps = 0;
        let length = 3 + draw.below(4);
        json!(draw.entries(length, 2, &mut Vec::new()))
    });
    let drawn: Vec<Value> = plain.into_iter().chain(drawn).collect();
    let bench = Bench::new(url, &drawn).await;
    let mut found = Found::default();
    for (at, steps) in drawn.iter().enumerate() {
        let queued = at % 3 == 1;
        // Every fourth is stopped before one of its steps, if it gets there.
        let stop = (at % 4 == 3).then(|| format!("s{}", 2 + at / 4 % 4));
        let course = |dies_at| Course {
            dies_at,
            stops_at: stop.clone(),
            ..Course::default()
        };
        let run = format!("r{at}");
        let (whole, passed) = bench.ran(at, &run, queued, course(None)).await;
        for point in 1..=passed.points {
            let run = format!("{run}-{point}");
            let (left, passed) = bench.ran(at, &run, queued, course(Some(point))).await;
            found.runs += 1;
            *found.ends.entry(left.status.as_str()).or_default() += 1;
            // Whether a run was stopped in time is a race; what stands is not.
            let same = beside || stop.is_some() || left == whole;
            if !same || !passed.broken.is_empty() {
                let broken = &passed.broken;
                found.wrong.push(format!(
                    "{run} queued: {queued}\n  whole {whole:?}\n  left  {left:?}\n  {broken:?}\n  {steps}"
                ));
            }
        }
    }
    found
}

fn judge(name: &str, found: &Found) {
    let (runs, wrong) = (found.runs, found.wrong.len());
    eprintln!(
        "{name}: {wrong} wrong of {runs} runs cut short, {:?}",
        found.ends
    );
    let few: Vec<&str> = found.wrong.iter().take(3).map(String::as_str).collect();
    assert_eq!(wrong, 0, "{}", few.join("\n"));
    for end in ["completed", "compensated", "cancelled"] {
        assert!(
            found.ends.contains_key(end),
            "none ended {end}: {:?}",
            found.ends
        );
    }
}

fn draws(few: usize) -> usize {
    let asked = std::env::var("BLOK_TEST_DRAWS").ok();
    asked.and_then(|n| n.parse().ok()).unwrap_or(few)
}

async fn on_sqlite(seed: u64, count: usize, beside: bool) -> Found {
    let name = format!("blok-751-{}-{seed}.sqlite", std::process::id());
    let path = std::env::temp_dir().join(name);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let found = kill_everywhere(&url, seed, count, beside).await;
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
    found
}

async fn on_postgres(seed: u64, count: usize, beside: bool) -> Option<Found> {
    let admin = std::env::var("BLOK_TEST_POSTGRES_URL").ok()?;
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let name = format!("reads_{now}");
    let scratch = ScratchDatabase::create(&admin, &name);
    let scratch = scratch.await.unwrap();
    let found = kill_everywhere(scratch.url(), seed, count, beside).await;
    scratch.drop_database().await.unwrap();
    Some(found)
}

/// Holds a step that acts, after its start was stored, until the branch beside it has read: as a
/// slow answer of the budgets or the secrets would.
struct Hold(Arc<Notify>);

#[async_trait]
impl StepLayer for Hold {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        if req.contract.id == "h/act@1" {
            self.0.notified().await;
        }
        next.run(req).await
    }
}

/// Reads, or acts and answers what of the read is stored then.
struct Late(NodeContract, Arc<SqlStore>);

#[async_trait]
impl NodeHandler for Late {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.0.id == "h/read@1" {
            return Ok(json!("new"));
        }
        let run = ctx.run_id.as_deref().unwrap();
        if ctx.step_key.as_deref() == Some("p0:never") {
            let rows = self.1.finished_steps(run, u64::MAX).await?;
            let keys: BTreeSet<String> = rows.into_iter().map(|(key, _)| key).collect();
            return Ok(json!(keys));
        }
        Ok(json!(self.1.get_step(run, "p0:read").await?))
    }
}

/// Outside the journal: says that this step without effects ended.
struct Told(Arc<Notify>, &'static str);

#[async_trait]
impl StepLayer for Told {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let reads = req.options.key.as_deref() == Some(self.1);
        let ran = next.run(req).await;
        if reads {
            // Once the other branch wrote its start, and waits in `Hold`.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            self.0.notify_one();
        }
        ran
    }
}

/// What a branch reads while an effect beside it gets ready is stored when that acts: the value, or,
/// of steps with `never`, their digests and what the branch decided by them (ADR 0083).
async fn a_late_read_is_stored(url: &str, never: bool) {
    let store = Arc::new(SqlStore::connect(url).await.unwrap());
    let read = Arc::new(Notify::new());
    let part = |id: &str, effect: &str| {
        let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
        contract.effects = vec![effect.to_owned()];
        Arc::new(Late(contract, Arc::clone(&store)))
    };
    let (acts, last) = if never {
        ("never", "then")
    } else {
        ("act", "read")
    };
    let mut beside = step("read", "h/read@1", json!({}));
    if never {
        let mut then = step("then", "h/read@1", json!({}));
        beside["neverStore"] = json!(true);
        then["neverStore"] = json!(true);
        then["if"] = json!("${read} == 'new'");
        let both = json!([beside, then]);
        beside = json!({ "conditions": [{ "if": "${request.body.no} == null", "steps": both }] });
    }
    let branches = [step(acts, "h/act@1", json!({})), beside];
    let result = format!("${{{acts}}}");
    let raw = json!({ "name": "late", "result": result, "steps": [{ "parallel": branches }] });
    let engine = EngineBuilder::new()
        .node(part("h/read@1", "db.read"))
        .node(part("h/act@1", "mail"))
        .workflow("workflows/late@1", serde_json::from_value(raw).unwrap())
        .outer_layer(Arc::new(Told(Arc::clone(&read), last)))
        .layer(Arc::new(Hold(read)))
        .journal(Arc::<SqlStore>::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0;
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let options = CallOptions {
        run_id: Some(format!("late-{now}")),
        ..CallOptions::default()
    };
    let ran = engine.call_with_options("workflows/late@1", json!({}), options);
    let stored = ran.await.unwrap();
    if never {
        let own = ["read~read", "then~if", "then~read", "~key"];
        let keys: Vec<&str> = stored
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let found = |own: &&str| keys.iter().any(|key| key.ends_with(*own));
        assert!(own.iter().all(found), "{keys:?}");
    } else {
        assert_eq!(stored, json!("new"), "stored when the step acts");
    }
}

#[tokio::test]
async fn what_a_branch_reads_while_an_effect_gets_ready_is_stored_first() {
    for never in [false, true] {
        a_late_read_is_stored("sqlite::memory:", never).await;
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            a_late_read_is_stored(&url, never).await;
        }
    }
}

#[tokio::test]
async fn a_run_cut_short_anywhere_ends_as_the_whole_one_on_sqlite() {
    judge(
        "one by one, sqlite",
        &on_sqlite(7_751, draws(24), false).await,
    );
}

#[tokio::test]
async fn a_run_cut_short_anywhere_ends_as_the_whole_one_on_postgres() {
    if let Some(found) = on_postgres(7_752, draws(24), false).await {
        judge("one by one, postgres", &found);
    }
}

#[tokio::test]
async fn what_a_run_read_before_an_effect_stands_beside_other_branches_on_sqlite() {
    judge(
        "side by side, sqlite",
        &on_sqlite(7_753, draws(24), true).await,
    );
}

#[tokio::test]
async fn what_a_run_read_before_an_effect_stands_beside_other_branches_on_postgres() {
    if let Some(found) = on_postgres(7_754, draws(24), true).await {
        judge("side by side, postgres", &found);
    }
}
