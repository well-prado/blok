//! BLOK-750 (ADR 0083): every order of up to five steps out of a read, an effect that changes what is
//! read (alone or in a `transaction` block), a step that fails once, a decision, a list and a step
//! that sends what was read. Each runs as it is and with `neverStore` on its reads, the failure a
//! passing error or the death of the process, and is tried again until it ends.
//!
//! With `neverStore` a run may refuse to go on (`output_not_kept`) where the other goes on. It never
//! ends `completed` having done anything else than the other did, nor does it send twice.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
    SqlGateway,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

const LETTERS: [char; 7] = ['R', 'E', 'T', 'F', 'D', 'L', 'S'];

#[derive(Default)]
struct World {
    ids: Mutex<Vec<&'static str>>,
    /// Everything done outside, in order.
    done: Mutex<Vec<String>>,
    failed: AtomicBool,
    dies: AtomicBool,
    died: Notify,
}

impl World {
    /// As it is before a run.
    fn begin(&self, dies: bool) {
        *self.ids.lock().unwrap() = vec!["a", "b", "c"];
        self.done.lock().unwrap().clear();
        self.failed.store(false, Ordering::SeqCst);
        self.dies.store(dies, Ordering::SeqCst);
    }
}

impl World {
    fn did(&self, what: String) {
        self.done.lock().unwrap().push(what);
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
                return Ok(
                    json!({ "ids": ids, "state": if ids.len() == 3 { "new" } else { "old" } }),
                );
            }
            // Takes the first order out: each time it is read again there is less.
            "w/take@1" | "w/take-db@1" => {
                let mut ids = world.ids.lock().unwrap();
                if !ids.is_empty() {
                    ids.remove(0);
                }
                world.did(step);
            }
            "w/fail@1" => {
                if !world.failed.swap(true, Ordering::SeqCst) {
                    if world.dies.load(Ordering::SeqCst) {
                        world.died.notify_one();
                        std::future::pending::<()>().await;
                    }
                    let away = BlokError::new("away", "No.", "w/fail@1", ErrorCategory::Dependency);
                    return Err(away.with_retryable(true));
                }
                world.did(step);
            }
            _ => world.did(format!("{step} {}", input["what"])),
        }
        Ok(json!({ "ok": true }))
    }
}

/// The workflow of an order such as `REFD`; `None` for one that decides by a read that never was.
fn workflow(order: &[char], never: bool) -> Option<Workflow> {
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
            'E' => step("take"),
            'T' => json!({ "transaction": name, "steps": [step("take-db")] }),
            'F' => step("fail"),
            _ => {
                let read = read.as_ref()?;
                let mut send = step("send");
                match letter {
                    'D' => {
                        send["inputs"] = json!({ "what": "news" });
                        json!({ "conditions": [
                            { "if": format!("${{{read}.state}} == 'new'"), "steps": [send] }] })
                    }
                    'L' => {
                        send["each"] = json!(format!("${{{read}.ids}}"));
                        send["inputs"] = json!({ "what": "${item}" });
                        send
                    }
                    _ => {
                        send["inputs"] = json!({ "what": format!("${{{read}.ids}}") });
                        send
                    }
                }
            }
        });
    }
    let raw = json!({ "name": "order", "steps": steps, "result": { "ok": true } });
    Some(serde_json::from_value(raw).unwrap())
}

/// The workflows of a share of the orders, on one engine, and the world they change.
struct Bench {
    engine: Engine,
    store: Arc<SqlStore>,
    world: Arc<World>,
    clock: Arc<FixedClock>,
}

impl Bench {
    fn new(store: &Arc<SqlStore>, workflows: Vec<(String, Workflow)>) -> Self {
        let world = Arc::<World>::default();
        let clock = Arc::new(FixedClock::new(1_000_000));
        let part = |id: &str, effect: &str| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.effects = vec![effect.to_owned()];
            Arc::new(Part(contract, Arc::clone(&world)))
        };
        let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
        let sql: Arc<dyn SqlGateway> = Arc::<SqlStore>::clone(store);
        let ticks: Arc<dyn Clock> = Arc::<FixedClock>::clone(&clock);
        let builder = EngineBuilder::new()
            .node(part("w/read@1", "db.read"))
            .node(part("w/take@1", "stock"))
            .node(part("w/take-db@1", "db"))
            .node(part("w/fail@1", "mail"))
            .node(part("w/send@1", "mail"))
            .journal(journal)
            .sql(sql)
            .clock(ticks);
        let all = workflows.into_iter();
        let builder = all.fold(builder, |builder, (id, wf)| builder.workflow(id, wf));
        Self {
            engine: builder.build().unwrap().0,
            store: Arc::clone(store),
            world,
            clock,
        }
    }

    /// What a run of the workflow `id` did outside, and how it ended.
    async fn ran(&self, id: &str, dies: bool) -> (Vec<String>, String) {
        self.world.begin(dies);
        let run_id = format!("{id}-{dies}");
        let options = CallOptions {
            run_id: Some(run_id.clone()),
            ..CallOptions::default()
        };
        // A call dropped where it waits is a process that died there.
        tokio::select! {
            _ = self.engine.call_with_options(id, json!({}), options) => {}
            () = self.world.died.notified() => {}
        }
        for _ in 0..6 {
            let run = self.store.get_run(&run_id).await.unwrap().unwrap();
            if run.status.has_ended() {
                let done = self.world.done.lock().unwrap().clone();
                let status = run.status.as_str().to_owned();
                return (done, run.error.unwrap_or(status));
            }
            self.clock.advance_ms(3_600_000);
            let _ = self.engine.resume_run(&run_id).await;
        }
        panic!("{run_id} never ended");
    }
}

fn orders() -> Vec<Vec<char>> {
    let mut all: Vec<Vec<char>> = vec![Vec::new()];
    let mut found = Vec::new();
    for _ in 0..5 {
        all = all
            .iter()
            .flat_map(|order| LETTERS.map(|letter| [order.as_slice(), &[letter]].concat()))
            .filter(|order| order.iter().filter(|l| **l == 'F').count() <= 1)
            .collect();
        let uses = |order: &&Vec<char>| {
            order.contains(&'F') && order.iter().any(|letter| "DLS".contains(*letter))
        };
        found.extend(all.iter().filter(uses).cloned());
    }
    found
}

/// Runs `orders` both ways: how many ended the same, how many refused, and what went wrong.
async fn compare(store: Arc<SqlStore>, orders: Vec<Vec<char>>) -> (usize, usize, Vec<String>) {
    let name = |order: &Vec<char>| order.iter().collect::<String>();
    let both = orders.iter().filter_map(|order| {
        let plain = format!("workflows/{}-plain@1", name(order));
        let never = format!("workflows/{}-never@1", name(order));
        Some([
            (plain, workflow(order, false)?),
            (never, workflow(order, true)?),
        ])
    });
    let both: Vec<_> = both.collect();
    let ids: Vec<_> = both
        .iter()
        .map(|[a, b]| (a.0.clone(), b.0.clone()))
        .collect();
    let bench = Bench::new(&store, both.into_iter().flatten().collect());
    let (mut same, mut refused, mut wrong) = (0, 0, Vec::new());
    for (plain, never) in ids {
        for dies in [false, true] {
            let (want, end) = bench.ran(&plain, dies).await;
            assert_eq!(end, "completed", "{plain}");
            let (did, end) = bench.ran(&never, dies).await;
            if end == "completed" && did == want {
                same += 1;
            } else if end.starts_with("[output_not_kept]") && want.starts_with(&did) {
                refused += 1;
            } else {
                wrong.push(format!(
                    "{never}, dies: {dies}: {end}, did {did:?}, not {want:?}"
                ));
            }
        }
    }
    (same, refused, wrong)
}

fn judge(found: Vec<(usize, usize, Vec<String>)>) {
    let same: usize = found.iter().map(|one| one.0).sum();
    let refused: usize = found.iter().map(|one| one.1).sum();
    let wrong: Vec<String> = found.into_iter().flat_map(|one| one.2).collect();
    let few = wrong
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        wrong.is_empty(),
        "{} wrong, {same} the same, {refused} refused:\n{few}",
        wrong.len()
    );
    // It is no proof that everything is refused, nor that nothing is.
    assert!(
        same > 1 && refused > 1,
        "{same} the same, {refused} refused"
    );
    eprintln!("{same} the same, {refused} refused");
}

/// Every order on `SQLite`, in four shares with a database each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_order_of_steps_ends_well_with_something_left_out_on_sqlite() {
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
async fn no_order_of_steps_ends_well_with_something_left_out_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let name = format!("orders_{now}");
    let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
    let store = Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    let some = orders().into_iter().step_by(23).collect();
    judge(vec![compare(store, some).await]);
}
