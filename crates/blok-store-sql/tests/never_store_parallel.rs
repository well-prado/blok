//! BLOK-750 (ADR 0083): workflows drawn at random, with branches side by side, conditions inside
//! conditions, lists that run several items at once, reads with `neverStore`, effects that change what
//! is read and a step that fails once or whose process dies.
//!
//! Side by side, a read may come before or after an effect of another branch, so two runs of one
//! workflow may both be right and differ, with `neverStore` or without. So a run is not held against
//! another one but against itself: a run that ends `completed` did exactly what the workflow says for
//! **one** value of each read, out of those the read returned to it. A run that refuses did nothing
//! that contradicts itself. `BLOK_TEST_DRAWS` sets how many are drawn.
//!
//! The plain runs show that the measure is fair: with a passing error it finds nothing wrong in them. When
//! the process dies while branches work side by side, a few of them do go two ways. A step with an
//! outside effect starts before what its run read so far is stored, so the next try reads it anew.
//! With `neverStore` that is stored first, and there is none.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use tokio::sync::Notify;

type Ids = Vec<&'static str>;
/// What was done: the step, and what it was given.
type Did = (String, String);

#[derive(Default)]
struct World {
    ids: Mutex<Ids>,
    done: Mutex<Vec<Did>>,
    /// Every value each read returned in the run.
    reads: Mutex<BTreeMap<String, Vec<Ids>>>,
    failed: AtomicBool,
    dies: AtomicBool,
    died: Notify,
}

struct Part(NodeContract, Arc<World>);

/// A step's own name in its key: `c1:s4[2]` is `s4[2]`.
fn own(key: Option<&String>) -> String {
    let key = key.map(String::as_str).unwrap_or_default();
    key.rsplit(':').next().unwrap_or_default().to_owned()
}

#[async_trait]
impl NodeHandler for Part {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let world = &self.1;
        let step = own(ctx.step_key.as_ref());
        // Lets the branches beside it go on, in one order or another.
        for _ in 0..step.len() % 3 {
            tokio::task::yield_now().await;
        }
        let mut what = String::new();
        match self.0.id.as_str() {
            "w/read@1" => {
                let ids = world.ids.lock().unwrap().clone();
                let mut reads = world.reads.lock().unwrap();
                reads.entry(step).or_default().push(ids.clone());
                return Ok(json!({ "ids": ids, "count": ids.len() }));
            }
            "w/take@1" => {
                let mut ids = world.ids.lock().unwrap();
                if !ids.is_empty() {
                    ids.remove(0);
                }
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
            }
            _ => what = input["what"].to_string(),
        }
        world.done.lock().unwrap().push((step, what));
        Ok(json!({ "ok": true }))
    }
}

/// A part of a workflow, by the names of its steps.
#[derive(Debug, Clone)]
enum Entry {
    Read(String),
    Take(String),
    Fail(String),
    Send(String, String),
    Each(String, String, usize),
    /// Read, how many ids it must have, then and else.
    If(String, usize, Vec<Entry>, Vec<Entry>),
    Beside(Vec<Entry>),
}

/// Numbers that look random and are the same on every machine.
struct Draw {
    state: u64,
    steps: usize,
    fails: bool,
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

    fn entries(&mut self, count: usize, depth: usize, reads: &mut Vec<String>) -> Vec<Entry> {
        (0..count).map(|_| self.entry(depth, reads)).collect()
    }

    fn entry(&mut self, depth: usize, reads: &mut Vec<String>) -> Entry {
        let kind = self.below(12);
        let name = self.name();
        let known = (!reads.is_empty()).then(|| reads[self.below(reads.len())].clone());
        match (kind, known) {
            (0..=3, Some(read)) if depth > 0 && kind < 2 => {
                let (then, otherwise) = (1 + self.below(3), self.below(2));
                let count = 1 + self.below(3);
                let then = self.entries(then, depth - 1, &mut reads.clone());
                let otherwise = self.entries(otherwise, depth - 1, &mut reads.clone());
                Entry::If(read, count, then, otherwise)
            }
            (2..=4, Some(read)) => Entry::Each(name, read, 1 + self.below(3)),
            (5, Some(read)) => Entry::Send(name, read),
            (6 | 7, _) if depth > 0 => {
                let branches = 2 + self.below(2);
                let mut found = Vec::new();
                let branches = (0..branches)
                    .map(|_| {
                        let mut own = reads.clone();
                        let entry = self.entry(depth - 1, &mut own);
                        found.extend(own.into_iter().filter(|read| !reads.contains(read)));
                        entry
                    })
                    .collect();
                reads.extend(found);
                Entry::Beside(branches)
            }
            (8, _) if !self.fails => {
                self.fails = true;
                Entry::Fail(name)
            }
            (9 | 10, _) => Entry::Take(name),
            _ => {
                reads.push(name.clone());
                Entry::Read(name)
            }
        }
    }
}

/// A step; every third one takes its own failure as data, a third of those for each item.
fn step(name: &str, node: &str) -> Value {
    let mut step = json!({ "name": name, "node": format!("w/{node}@1") });
    let at: usize = name[1..].parse().unwrap();
    if at.is_multiple_of(3) && node != "read" {
        step["catch"] = json!({ "as": format!("{name}-no") });
    }
    step
}

fn rendered(entries: &[Entry], never: bool) -> Vec<Value> {
    let one = |entry: &Entry| match entry {
        Entry::Read(name) => {
            let mut read = step(name, "read");
            read["neverStore"] = json!(never);
            read
        }
        Entry::Take(name) => step(name, "take"),
        Entry::Fail(name) => step(name, "fail"),
        Entry::Send(name, read) => {
            let mut send = step(name, "send");
            send["inputs"] = json!({ "what": format!("${{{read}.ids}}") });
            send
        }
        Entry::Each(name, read, at_once) => {
            let mut send = step(name, "send");
            send["each"] = json!(format!("${{{read}.ids}}"));
            send["concurrency"] = json!(at_once);
            if name.len() % 2 == 1 && !send["catch"].is_null() {
                send["catch"]["items"] = json!(true);
            }
            send["inputs"] = json!({ "what": "${item}" });
            send
        }
        Entry::If(read, count, then, otherwise) => json!({ "conditions": [
            { "if": format!("${{{read}.count}} >= {count}"), "steps": rendered(then, never) },
            { "else": rendered(otherwise, never) }
        ] }),
        Entry::Beside(branches) => json!({ "parallel": rendered(branches, never) }),
    };
    entries.iter().map(one).collect()
}

/// What the workflow does when its reads return `values`; `None` when it needs one that never ran.
fn says(entries: &[Entry], values: &BTreeMap<String, Ids>, did: &mut BTreeSet<Did>) -> Option<()> {
    for entry in entries {
        match entry {
            Entry::Read(name) => drop(values.get(name)?),
            Entry::Take(name) | Entry::Fail(name) => {
                did.insert((name.clone(), String::new()));
            }
            Entry::Send(name, read) => {
                did.insert((name.clone(), json!(values.get(read)?).to_string()));
            }
            Entry::Each(name, read, _) => {
                for (at, id) in values.get(read)?.iter().enumerate() {
                    did.insert((format!("{name}[{at}]"), json!(id).to_string()));
                }
            }
            Entry::If(read, count, then, otherwise) => {
                let holds = values.get(read)?.len() >= *count;
                says(if holds { then } else { otherwise }, values, did)?;
            }
            Entry::Beside(branches) => says(branches, values, did)?,
        }
    }
    Some(())
}

/// Whether one value of each read explains all that was done.
fn explained(entries: &[Entry], reads: &BTreeMap<String, Vec<Ids>>, done: &BTreeSet<Did>) -> bool {
    let mut choices = vec![BTreeMap::new()];
    for (name, values) in reads {
        let values: BTreeSet<&Ids> = values.iter().collect();
        choices = choices
            .iter()
            .flat_map(|known: &BTreeMap<String, Ids>| {
                values.iter().map(|value| {
                    let mut with = known.clone();
                    with.insert(name.clone(), (*value).clone());
                    with
                })
            })
            .collect();
    }
    choices.iter().any(|values| {
        let mut did = BTreeSet::new();
        says(entries, values, &mut did).is_some() && did == *done
    })
}

#[derive(Debug, Default)]
struct Found {
    completed: usize,
    refused: usize,
    /// Completed as it should, and not as the same workflow without the option did this time.
    other_order: usize,
    wrong: Vec<String>,
}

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
        let ticks: Arc<dyn Clock> = Arc::<FixedClock>::clone(&clock);
        let builder = EngineBuilder::new()
            .node(part("w/read@1", "db.read"))
            .node(part("w/take@1", "stock"))
            .node(part("w/fail@1", "mail"))
            .node(part("w/send@1", "mail"))
            .journal(journal)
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

    /// How a run of the workflow `id` ended; the world says the rest.
    async fn ran(&self, id: &str, dies: bool) -> String {
        *self.world.ids.lock().unwrap() = vec!["a", "b", "c"];
        self.world.done.lock().unwrap().clear();
        self.world.reads.lock().unwrap().clear();
        self.world.failed.store(false, Ordering::SeqCst);
        self.world.dies.store(dies, Ordering::SeqCst);
        let run_id = format!("{id}-{dies}");
        let options = CallOptions {
            run_id: Some(run_id.clone()),
            ..CallOptions::default()
        };
        tokio::select! {
            ended = self.engine.call_with_options(id, json!({}), options) => {
                if ended.is_ok() {
                    return "completed".to_owned();
                }
            }
            () = self.world.died.notified() => {}
        }
        for _ in 0..6 {
            let run = self.store.get_run(&run_id).await.unwrap().unwrap();
            if run.status.has_ended() {
                return run.error.unwrap_or_else(|| run.status.as_str().to_owned());
            }
            self.clock.advance_ms(3_600_000);
            let _ = self.engine.resume_run(&run_id).await;
        }
        panic!("{run_id} never ended");
    }

    async fn judge(&self, entries: &[Entry], at: usize, dies: bool, found: &mut Found) {
        let mut plain = None;
        for never in [false, true] {
            let kind = if at.is_multiple_of(2) { "w" } else { "p" };
            let id = format!("workflows/{kind}{at}-{never}@1");
            let end = self.ran(&id, dies).await;
            let all = self.world.done.lock().unwrap().clone();
            let reads = self.world.reads.lock().unwrap().clone();
            let done: BTreeSet<Did> = all.iter().cloned().collect();
            let steps: BTreeSet<&String> = done.iter().map(|(step, _)| step).collect();
            // A step cut off with its process may act again, as any does; never with something else.
            let once = steps.len() == done.len() && (dies || all.len() == done.len());
            let right = match end.as_str() {
                "completed" => explained(entries, &reads, &done),
                refused => never && refused.starts_with("[output_not_kept]"),
            };
            if !once || !right {
                let how = format!("w{at} never: {never}, dies: {dies}: {end}");
                found.wrong.push(format!(
                    "{how}\n  did {all:?}\n  read {reads:?}\n  {entries:?}"
                ));
            } else if never && end == "completed" {
                found.completed += 1;
                found.other_order += usize::from(plain.as_ref() != Some(&done));
            } else if never {
                found.refused += 1;
            }
            plain = Some(done);
        }
    }
}

/// Draws `count` workflows that use a read and fail once, and runs each both ways.
async fn compare(store: Arc<SqlStore>, seed: u64, count: usize) -> Found {
    let mut draw = Draw {
        state: seed,
        steps: 0,
        fails: false,
    };
    let mut drawn: Vec<Vec<Entry>> = Vec::new();
    while drawn.len() < count {
        (draw.steps, draw.fails) = (0, false);
        let length = 3 + draw.below(4);
        let entries = draw.entries(length, 2, &mut Vec::new());
        let text = format!("{entries:?}");
        if draw.fails
            && ["Send", "Each", "If"]
                .iter()
                .any(|used| text.contains(used))
        {
            drawn.push(entries);
        }
    }
    let of = |at: usize, entries: &[Entry], never: bool| {
        let steps = rendered(entries, never);
        let raw = json!({ "name": "drawn", "steps": steps, "result": { "ok": true } });
        let workflow = serde_json::from_value(raw).unwrap();
        (format!("workflows/w{at}-{never}@1"), workflow)
    };
    // Every other one runs as a step of a workflow that takes its failure as data.
    let calls = |id: &str| {
        let call = json!({ "name": "call", "node": id, "catch": { "as": "no" } });
        let raw = json!({ "name": "calls", "steps": [call], "result": { "ok": true } });
        (id.replace("/w", "/p"), serde_json::from_value(raw).unwrap())
    };
    let all = drawn.iter().enumerate().flat_map(|(at, entries)| {
        let own = [of(at, entries, false), of(at, entries, true)];
        let calls = [calls(&own[0].0), calls(&own[1].0)];
        own.into_iter().chain(calls)
    });
    let bench = Bench::new(&store, all.collect());
    let mut found = Found::default();
    for (at, entries) in drawn.iter().enumerate() {
        for dies in [false, true] {
            bench.judge(entries, at, dies, &mut found).await;
        }
    }
    found
}

fn judge(all: &[Found]) {
    let count = |of: fn(&Found) -> usize| all.iter().map(of).sum::<usize>();
    let (completed, refused) = (count(|f| f.completed), count(|f| f.refused));
    let other = count(|f| f.other_order);
    let wrong: Vec<&String> = all.iter().flat_map(|found| &found.wrong).collect();
    let of = |kind: &str| wrong.iter().filter(|one| one.contains(kind)).count();
    let (plain, never) = (of("never: false"), of("never: true"));
    let ours = |one: &&&String| one.contains("never: true") || one.contains("dies: false");
    let few = wrong.iter().filter(ours).take(4);
    let few: Vec<&str> = few.map(|one| one.as_str()).collect();
    eprintln!(
        "{completed} completed ({other} in another order of branches than the plain run), {refused} refused, {never} wrong, {plain} wrong without the option"
    );
    assert_eq!(never, 0, "{}", few.join("\n"));
    assert_eq!(of("dies: false"), 0, "{}", few.join("\n"));
    assert!(completed > refused && refused > 0);
}

fn draws() -> usize {
    let asked = std::env::var("BLOK_TEST_DRAWS").ok();
    asked.and_then(|n| n.parse().ok()).unwrap_or(600)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drawn_workflows_do_what_one_reading_says_on_sqlite() {
    let shares = [11_u64, 222, 3_333, 44_444].map(|seed| {
        tokio::spawn(async move {
            let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
            compare(store, seed, draws() / 4).await
        })
    });
    let done = futures::future::join_all(shares).await;
    let done: Vec<Found> = done.into_iter().map(Result::unwrap).collect();
    judge(&done);
}

#[tokio::test]
async fn drawn_workflows_do_what_one_reading_says_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let scratch = ScratchDatabase::create(&admin, &format!("drawn_{now}"))
        .await
        .unwrap();
    let store = Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    judge(&[compare(store, 555, draws() / 10).await]);
}
