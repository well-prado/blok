//! BLOK-750 (ADR 0083): a run that is stopped, or whose time is over, undoes what it did, whatever it
//! read with `neverStore` before. Every order of up to five steps out of a read, an effect with an
//! `undo`, a step that fails once, a wait, a condition, a list and a gate (a step with no effect that
//! refuses what was read) is stopped where the run rests:
//! after a passing error, after its process died, or at the wait. It is cancelled with its undos and
//! without them, or runs out of time; the undos work, one fails, or the process dies in one. Each
//! ends as the same workflow without the option does.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
    RunRecord, RunStatus, SignalTarget,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

const LETTERS: [char; 7] = ['R', 'E', 'F', 'W', 'D', 'L', 'G'];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Undo {
    #[default]
    Works,
    Fails,
    Dies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    CancelAndUndo,
    CancelOnly,
    Timeout,
}

#[derive(Default)]
struct World {
    ids: Mutex<Vec<&'static str>>,
    done: Mutex<Vec<String>>,
    failed: AtomicBool,
    dies: AtomicBool,
    undo: Mutex<Undo>,
    undone: AtomicBool,
    died: Notify,
}

impl World {
    fn begin(&self, dies: bool, undo: Undo) {
        *self.ids.lock().unwrap() = vec!["a", "b", "c"];
        self.done.lock().unwrap().clear();
        self.failed.store(false, Ordering::SeqCst);
        self.dies.store(dies, Ordering::SeqCst);
        *self.undo.lock().unwrap() = undo;
        self.undone.store(false, Ordering::SeqCst);
    }

    fn did(&self, what: String) {
        self.done.lock().unwrap().push(what);
    }

    async fn die(&self) {
        self.died.notify_one();
        std::future::pending::<()>().await;
    }
}

struct Part(NodeContract, Arc<World>);

#[async_trait]
impl NodeHandler for Part {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let world = &self.1;
        let step = ctx.step_key.clone().unwrap_or_default();
        match self.0.id.as_str() {
            "w/read@1" => {
                let ids = world.ids.lock().unwrap().clone();
                let state = if ids.len() == 3 { "new" } else { "old" };
                return Ok(json!({ "ids": ids, "state": state }));
            }
            "w/take@1" => {
                world.ids.lock().unwrap().pop();
                world.did(step);
            }
            "w/fail@1" => {
                if !world.failed.swap(true, Ordering::SeqCst) {
                    if world.dies.load(Ordering::SeqCst) {
                        world.die().await;
                    }
                    let away = BlokError::new("away", "No.", "w/fail@1", ErrorCategory::Dependency);
                    return Err(away.with_retryable(true));
                }
                world.did(step);
            }
            // The first undo that comes is the one that goes wrong.
            "w/back@1" => {
                let undo = *world.undo.lock().unwrap();
                if undo != Undo::Works && !world.undone.swap(true, Ordering::SeqCst) {
                    if undo == Undo::Dies {
                        world.die().await;
                    }
                    return Err(ctx.fail("stays", "It stays."));
                }
                world.did(step);
            }
            "w/gate@1" if input["state"] == json!("old") => {
                return Err(ctx.fail("barred", "It may not go on."));
            }
            "w/gate@1" => {}
            _ => world.did(format!("{step} {}", input["what"])),
        }
        Ok(json!({ "ok": true }))
    }
}

/// The workflow of an order such as `REWD`; `None` for one that uses a read that never was.
fn workflow(order: &[char], never: bool, timeout: bool) -> Option<Workflow> {
    let mut steps = Vec::new();
    let mut read = None;
    for (at, letter) in order.iter().enumerate() {
        let name = format!("s{at}");
        let step = |node: &str| json!({ "name": name, "node": format!("w/{node}@1") });
        steps.push(match letter {
            'R' => {
                read = Some(name.clone());
                let mut read = step("read");
                read["neverStore"] = json!(never);
                read
            }
            'E' => {
                let mut take = step("take");
                take["undo"] = json!([{ "name": format!("back{at}"), "node": "w/back@1" }]);
                take
            }
            'F' => step("fail"),
            'W' => json!({ "name": name, "wait": { "event": "never" } }),
            'D' => {
                let mut send = step("send");
                send["inputs"] = json!({ "what": "news" });
                let new = format!("${{{}.state}} == 'new'", read.as_ref()?);
                json!({ "conditions": [{ "if": new, "steps": [send] }] })
            }
            'G' => {
                let mut gate = step("gate");
                gate["inputs"] = json!({ "state": format!("${{{}.state}}", read.as_ref()?) });
                // Its own output is stored or not, and its refusal taken or not, by its place.
                gate["neverStore"] = json!(never && at % 2 == 1);
                if at % 3 == 2 {
                    gate["catch"] = json!({ "as": format!("no{at}") });
                }
                gate
            }
            _ => {
                let mut send = step("send");
                send["each"] = json!(format!("${{{}.ids}}", read.as_ref()?));
                send["inputs"] = json!({ "what": "${item}" });
                send
            }
        });
    }
    let mut raw = json!({ "name": "order", "steps": steps, "result": { "ok": true } });
    if timeout {
        raw["timeout"] = json!("10m");
    }
    Some(serde_json::from_value(raw).unwrap())
}

struct Bench {
    engine: Engine,
    store: Arc<SqlStore>,
    world: Arc<World>,
    clock: Arc<FixedClock>,
    /// Begins the ids of its runs: one is told to stop by its id, process-wide, and the test on the
    /// other database runs beside this one.
    of: u32,
}

static BENCHES: AtomicU32 = AtomicU32::new(0);

impl Bench {
    fn new(store: &Arc<SqlStore>, workflows: Vec<(String, Workflow)>) -> Self {
        let world = Arc::<World>::default();
        let clock = Arc::new(FixedClock::new(1_000_000));
        let part = |id: &str, effect: &str| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            let effects = [effect].into_iter().filter(|effect| !effect.is_empty());
            contract.effects = effects.map(str::to_owned).collect();
            contract.errors = vec!["stays".to_owned(), "barred".to_owned()];
            Arc::new(Part(contract, Arc::clone(&world)))
        };
        let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
        let ticks: Arc<dyn Clock> = Arc::<FixedClock>::clone(&clock);
        let builder = EngineBuilder::new()
            .node(part("w/read@1", "db.read"))
            .node(part("w/take@1", "stock"))
            .node(part("w/back@1", "stock"))
            .node(part("w/fail@1", "mail"))
            .node(part("w/send@1", "mail"))
            .node(part("w/gate@1", ""))
            .journal(journal)
            .clock(ticks);
        let all = workflows.into_iter();
        let builder = all.fold(builder, |builder, (id, wf)| builder.workflow(id, wf));
        Self {
            engine: builder.build().unwrap().0,
            store: Arc::clone(store),
            world,
            clock,
            of: BENCHES.fetch_add(1, Ordering::SeqCst),
        }
    }

    async fn run(&self, run_id: &str) -> RunRecord {
        self.store.get_run(run_id).await.unwrap().unwrap()
    }

    /// `work` until it ends, or until its process dies in it.
    async fn lives(&self, work: impl Future<Output = ()>) {
        tokio::select! {
            () = work => {}
            () = self.world.died.notified() => {}
        }
    }

    /// What a run of the workflow `id` did, undos included, and how it ended once it was stopped.
    async fn stopped(&self, id: &str, stop: Stop, dies: bool, undo: Undo) -> (Vec<String>, String) {
        self.world.begin(dies, undo);
        let run_id = format!("{}-{id}-{stop:?}-{dies}-{undo:?}", self.of);
        let options = CallOptions {
            run_id: Some(run_id.clone()),
            ..CallOptions::default()
        };
        self.lives(async {
            let _ = self.engine.call_with_options(id, json!({}), options).await;
        })
        .await;
        // One a gate refused has ended, or undoes what it did, before anybody stops it.
        let rests = [RunStatus::Running, RunStatus::Waiting];
        if stop != Stop::Timeout && rests.contains(&self.run(&run_id).await.status) {
            let target = SignalTarget::Run(run_id.clone());
            let undoes = stop == Stop::CancelAndUndo;
            self.lives(async {
                let asked = self.engine.cancel_run(&target, "enough", None, undoes);
                asked.await.unwrap();
            })
            .await;
        }
        for _ in 0..8 {
            let run = self.run(&run_id).await;
            if run.status.has_ended() || run.status == RunStatus::Stuck {
                let done = self.world.done.lock().unwrap().clone();
                let code = run.error.unwrap_or_default();
                let code = code.split(']').next().unwrap_or_default().to_owned();
                return (done, format!("{} {code}", run.status.as_str()));
            }
            self.clock.advance_ms(3_600_000);
            self.lives(async {
                let _ = self.engine.resume_run(&run_id).await;
            })
            .await;
        }
        panic!("{run_id} never ended: {:?}", self.run(&run_id).await);
    }
}

fn orders() -> Vec<Vec<char>> {
    let mut all: Vec<Vec<char>> = vec![Vec::new()];
    let mut found = Vec::new();
    let times = |order: &[char], letter: char| order.iter().filter(|l| **l == letter).count();
    for _ in 0..5 {
        all = all
            .iter()
            .flat_map(|order| LETTERS.map(|letter| [order.as_slice(), &[letter]].concat()))
            .filter(|order| times(order, 'F') + times(order, 'W') <= 1)
            .collect();
        let rests = |order: &&Vec<char>| {
            (order.contains(&'F') || order.contains(&'W'))
                && order.contains(&'R')
                && order.contains(&'E')
        };
        found.extend(all.iter().filter(rests).cloned());
    }
    // Four steps say nearly all; `BLOK_TEST_EVERY_ORDER` runs the ones of five too, not one in six.
    let every = std::env::var_os("BLOK_TEST_EVERY_ORDER").is_some();
    let kept = |(at, order): (usize, Vec<char>)| {
        (every || order.len() < 5 || at % 6 == 0).then_some(order)
    };
    found.into_iter().enumerate().filter_map(kept).collect()
}

/// Runs `orders` both ways: how many ended alike, and the ones that did not.
async fn compare(store: Arc<SqlStore>, orders: Vec<Vec<char>>) -> (usize, Vec<String>) {
    let mut workflows = Vec::new();
    let mut ids = Vec::new();
    for order in orders {
        for timeout in [false, true] {
            let name: String = order.iter().collect();
            let id = |kind: &str| format!("workflows/{name}-{timeout}-{kind}@1");
            let one = |never| workflow(&order, never, timeout);
            if let (Some(plain), Some(never)) = (one(false), one(true)) {
                workflows.extend([(id("plain"), plain), (id("never"), never)]);
                ids.push((timeout, id("plain"), id("never")));
            }
        }
    }
    let bench = Bench::new(&store, workflows);
    let (mut same, mut wrong) = (0, Vec::new());
    for (timeout, plain, never) in ids {
        let stops: &[Stop] = if timeout {
            &[Stop::Timeout]
        } else {
            &[Stop::CancelAndUndo, Stop::CancelOnly]
        };
        for (stop, dies) in stops
            .iter()
            .flat_map(|stop| [(*stop, false), (*stop, true)])
        {
            for undo in [Undo::Works, Undo::Fails, Undo::Dies] {
                let want = bench.stopped(&plain, stop, dies, undo).await;
                let got = bench.stopped(&never, stop, dies, undo).await;
                if got == want {
                    same += 1;
                } else {
                    let how = format!("{never} {stop:?}, dies: {dies}, undo: {undo:?}");
                    wrong.push(format!("{how}: {got:?}, not {want:?}"));
                }
            }
        }
    }
    (same, wrong)
}

fn judge(found: Vec<(usize, Vec<String>)>) {
    let same: usize = found.iter().map(|one| one.0).sum();
    let wrong: Vec<String> = found.into_iter().flat_map(|one| one.1).collect();
    let few = wrong
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        wrong.is_empty(),
        "{} wrong, {same} the same:\n{few}",
        wrong.len()
    );
    assert!(same > 100, "{same}");
    eprintln!("{same} the same");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_run_undoes_what_it_did_on_sqlite() {
    let all = orders();
    let shares = (0..4).map(|share| {
        let mine = all.iter().skip(share).step_by(4).cloned().collect();
        tokio::spawn(async move {
            compare(Arc::new(SqlStore::in_memory_sqlite().await.unwrap()), mine).await
        })
    });
    let done = futures::future::join_all(shares).await;
    judge(done.into_iter().map(Result::unwrap).collect());
}

/// The same rows in Postgres, for a part of the orders.
#[tokio::test]
async fn a_stopped_run_undoes_what_it_did_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let scratch = ScratchDatabase::create(&admin, &format!("stops_{now}"))
        .await
        .unwrap();
    let store = Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    let some = orders().into_iter().step_by(37).collect();
    judge(vec![compare(store, some).await]);
}
