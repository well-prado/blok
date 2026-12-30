//! BLOK-750 (ADR 0083): workflows drawn at random, with branches side by side, conditions inside
//! conditions, lists that run several items at once, reads with `neverStore`, effects that change what
//! is read and a step that fails once or whose process dies. Among them are gates, steps with no effect that
//! refuse what they are given: with a `catch`, an `onError` or neither, for each item of a list, in
//! a `transaction`, in a workflow that is called, and beside effects that have an `undo`. Others wait, for
//! an event named by a read or for as long as one says, in the workflow itself and in one it calls, by a
//! step that may have `neverStore` in the place of what it calls. `check` refuses most of these waits: the
//! engine is told not to ask it, as it does not for the plan of a run that began before.
//!
//! Side by side, a read may come before or after an effect of another branch, so two runs of one
//! workflow may both be right and differ, with `neverStore` or without. So a run is not held against
//! another one but against itself: a run that ends `completed` did exactly what the workflow says for
//! **one** value of each read, out of those the read returned to it. One that ends by a gate's refusal
//! had one that refuses, did nothing that comes after it, and undid what has an `undo`. A run that ends
//! with `output_not_kept` did nothing that contradicts itself. `BLOK_TEST_DRAWS` sets how many are drawn.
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
    RunStatus, SignalTarget, SqlGateway,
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
            "w/copy@1" => return Ok(input["of"].clone()),
            "w/gate@1" => {
                let count = input["count"].as_u64().unwrap_or(u64::MAX);
                let bars = input["bars"].as_u64().is_some_and(|bars| count >= bars);
                if bars || input["item"] == json!("b") {
                    return Err(ctx.fail("barred", "It may not go on."));
                }
                return Ok(json!({ "ok": true }));
            }
            "w/take@1" | "w/take-db@1" => {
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
    /// Refuses a read of so many ids or more.
    Gate(String, String, usize),
    /// Refuses the item `b` of a read's ids.
    GateEach(String, String),
    /// Returns what it is given.
    Copy(String, String),
    /// A `transaction` with a gate between two writes: read, and how many ids it refuses.
    Block(String, String, usize),
    /// Waits for an event a read names, or for as many minutes as it has ids.
    Wait(String, String),
    /// A workflow that is given a read, refuses so many ids of it, and goes on with its own entries.
    Call(String, String, usize, Vec<Entry>),
}

/// The number in a step's name, by which it has what it has.
fn at(name: &str) -> usize {
    name[1..].parse().unwrap()
}

/// Every third step takes its own failure as data.
fn catches(name: &str) -> bool {
    at(name).is_multiple_of(3)
}

/// A wait for an event, and not for a time.
fn hears(name: &str) -> bool {
    at(name) % 3 != 1
}

/// A gate of these turns its refusal into another error, once it told of it.
fn renames(name: &str) -> bool {
    at(name) % 3 == 1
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
        let kind = self.below(21);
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
            (12 | 13, Some(read)) => Entry::Gate(name, read, 1 + self.below(4)),
            (14, Some(read)) => Entry::GateEach(name, read),
            (15, Some(read)) => {
                reads.push(name.clone());
                Entry::Copy(name, read)
            }
            (19 | 20, Some(read)) => Entry::Wait(name, read),
            (16, Some(read)) => Entry::Block(name, read, 1 + self.below(4)),
            (17, Some(read)) if depth > 0 => {
                let (bars, count) = (1 + self.below(4), 1 + self.below(3));
                Entry::Call(
                    name,
                    read,
                    bars,
                    self.entries(count, depth - 1, &mut Vec::new()),
                )
            }
            (8 | 18, _) if !self.fails => {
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

/// A step, which takes its own failure as data or not.
fn step(name: &str, node: &str) -> Value {
    let mut step = json!({ "name": name, "node": format!("w/{node}@1") });
    if catches(name) && node != "read" && node != "copy" {
        step["catch"] = json!({ "as": format!("{name}-no") });
    }
    step
}

/// A step that refuses; its own output is stored or not.
fn gate(name: &str, inputs: &Value, never: bool) -> Value {
    let mut gate = step(name, "gate");
    gate["inputs"] = inputs.clone();
    gate["neverStore"] = json!(never && at(name).is_multiple_of(2));
    if renames(name) {
        let told = json!({ "name": format!("{name}-told"), "node": "w/send@1", "inputs": { "what": "told" } });
        gate["onError"] = json!([told, { "fail": "renamed" }]);
    }
    gate
}

/// The workflow a `Call` runs.
fn called(id: &str, name: &str, never: bool) -> String {
    format!("{id}-{name}-{never}@1")
}

/// The entries of a workflow of the drawn one `id`; the workflows they call go to `calls`.
struct Render<'a> {
    id: &'a str,
    never: bool,
    /// Whether an effect has an `undo`.
    undoes: bool,
    /// Inside a call whose step has `neverStore`: its own steps say nothing of it.
    held: bool,
    calls: Vec<(String, Workflow)>,
}

fn workflow(steps: &[Value]) -> Workflow {
    let raw = json!({ "name": "drawn", "steps": steps, "result": { "ok": true } });
    serde_json::from_value(raw).unwrap()
}

impl Render<'_> {
    fn all(&mut self, entries: &[Entry]) -> Vec<Value> {
        entries.iter().map(|entry| self.one(entry)).collect()
    }

    #[allow(clippy::too_many_lines)] // one arm for each kind of entry
    fn one(&mut self, entry: &Entry) -> Value {
        let never = self.never;
        let count = |read: &str| format!("${{{read}.count}}");
        match entry {
            Entry::Read(name) => {
                let mut read = step(name, "read");
                read["neverStore"] = json!(never && !self.held);
                read
            }
            Entry::Take(name) => {
                let mut take = step(name, "take");
                if self.undoes {
                    take["undo"] = json!([{ "name": format!("{name}-back"), "node": "w/back@1" }]);
                }
                take
            }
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
            Entry::If(read, least, then, otherwise) => json!({ "conditions": [
                { "if": format!("{} >= {least}", count(read)), "steps": self.all(then) },
                { "else": self.all(otherwise) }
            ] }),
            Entry::Beside(branches) => json!({ "parallel": self.all(branches) }),
            Entry::Gate(name, read, bars) => {
                gate(name, &json!({ "count": count(read), "bars": bars }), never)
            }
            Entry::GateEach(name, read) => {
                let mut gate = gate(name, &json!({ "item": "${item}" }), never);
                gate["each"] = json!(format!("${{{read}.ids}}"));
                if !gate["catch"].is_null() {
                    gate["catch"]["items"] = json!(at(name).is_multiple_of(2));
                }
                gate
            }
            Entry::Copy(name, read) => {
                let mut copy = step(name, "copy");
                copy["inputs"] = json!({ "of": format!("${{{read}}}") });
                copy["neverStore"] = json!(never && at(name).is_multiple_of(2));
                copy
            }
            Entry::Block(name, read, bars) => {
                let write =
                    |part: &str| json!({ "name": format!("{name}{part}"), "node": "w/take-db@1" });
                let mut inside = gate(name, &json!({ "count": count(read), "bars": bars }), never);
                // A block takes no `catch`, and what an `onError` told could not be rolled back.
                let own = inside.as_object_mut().unwrap();
                own.retain(|field, _| field != "catch" && field != "onError");
                json!({ "transaction": format!("{name}-block"), "steps": [write("-1"), inside, write("-2")] })
            }
            Entry::Wait(name, read) if hears(name) => {
                json!({ "name": name, "wait": { "event": format!("go-{}", count(read)) } })
            }
            Entry::Wait(name, read) => {
                json!({ "name": name, "wait": { "for": format!("{}m", count(read)) } })
            }
            Entry::Call(name, read, bars, own) => {
                let id = called(self.id, name, never);
                let mut steps = vec![json!({ "name": format!("{name}-gate"), "node": "w/gate@1",
                    "inputs": { "count": "${request.body.count}", "bars": bars } })];
                let marked = never && at(name).is_multiple_of(2);
                let outer = self.held;
                self.held |= marked;
                steps.extend(self.all(own));
                self.held = outer;
                self.calls.push((id.clone(), workflow(&steps)));
                json!({ "name": name, "node": id, "neverStore": marked, "inputs": { "count": count(read) } })
            }
        }
    }
}

/// What the workflow does when its reads return `values`.
struct Says {
    values: BTreeMap<String, Ids>,
    did: BTreeSet<Did>,
    /// The effects it would undo.
    undoes: bool,
    taken: BTreeSet<String>,
}

/// Why a workflow does not go on.
enum Ends {
    /// A gate refused.
    Barred,
    /// It needs a read that never ran.
    Unread,
}

impl Says {
    fn read(&self, name: &str) -> Result<Ids, Ends> {
        self.values.get(name).cloned().ok_or(Ends::Unread)
    }

    fn did(&mut self, step: String, what: &Value) {
        let what = what
            .as_null()
            .map_or_else(|| what.to_string(), |()| String::new());
        self.did.insert((step, what));
    }

    /// What a gate that refuses leads to.
    fn bars(&mut self, name: &str) -> Result<(), Ends> {
        if catches(name) {
            return Ok(());
        }
        if renames(name) {
            self.did(format!("{name}-told"), &json!("told"));
            return Err(Ends::Barred);
        }
        Err(Ends::Barred)
    }

    fn all(&mut self, entries: &[Entry]) -> Result<(), Ends> {
        entries.iter().try_for_each(|entry| self.one(entry))
    }

    #[allow(clippy::too_many_lines)] // one arm for each kind of entry
    fn one(&mut self, entry: &Entry) -> Result<(), Ends> {
        match entry {
            Entry::Read(name) => drop(self.read(name)?),
            Entry::Take(name) => {
                self.did(name.clone(), &Value::Null);
                self.taken.insert(name.clone());
            }
            Entry::Fail(name) => self.did(name.clone(), &Value::Null),
            Entry::Send(name, read) => {
                let ids = self.read(read)?;
                self.did(name.clone(), &json!(ids));
            }
            Entry::Each(name, read, _) => {
                for (at, id) in self.read(read)?.iter().enumerate() {
                    self.did(format!("{name}[{at}]"), &json!(id));
                }
            }
            Entry::If(read, count, then, otherwise) => {
                let holds = self.read(read)?.len() >= *count;
                self.all(if holds { then } else { otherwise })?;
            }
            Entry::Beside(branches) => {
                // Each goes on to its own end, whatever became of the others. One that failed for a
                // passing reason is not tried again once a gate refused: it may not have read all.
                let mut end = Ok(());
                for branch in branches {
                    let own = self.one(branch);
                    if !matches!(end, Err(Ends::Barred)) && own.is_err() {
                        end = own;
                    }
                }
                end?;
            }
            Entry::Gate(name, read, bars) => {
                if self.read(read)?.len() >= *bars {
                    self.bars(name)?;
                }
            }
            Entry::GateEach(name, read) => {
                if self.read(read)?.contains(&"b") {
                    self.bars(name)?;
                }
            }
            Entry::Wait(name, read) => {
                let ids = self.read(read)?;
                if hears(name) {
                    self.did(name.clone(), &json!(ids.len()));
                }
            }
            Entry::Copy(name, read) => {
                let ids = self.read(read)?;
                self.values.insert(name.clone(), ids);
            }
            Entry::Block(name, read, bars) => {
                let ids = self.read(read)?;
                // The world is told of a write also when it rolls back.
                self.did(format!("{name}-1"), &Value::Null);
                if ids.len() >= *bars {
                    return Err(Ends::Barred);
                }
                self.did(format!("{name}-2"), &Value::Null);
            }
            Entry::Call(_, read, bars, own) => {
                if self.read(read)?.len() >= *bars {
                    return Err(Ends::Barred);
                }
                self.all(own)?;
            }
        }
        Ok(())
    }

    /// Whether a run that did `done` and ended with `end` did as it says: all of it, or, stopped by a
    /// gate, nothing but it, and undone.
    fn explains(
        mut self,
        entries: &[Entry],
        done: &BTreeSet<Did>,
        (end, parent): (&str, bool),
    ) -> bool {
        let said = self.all(entries);
        let acts = |(step, _): &&Did| !step.ends_with("-back");
        match said {
            Err(Ends::Unread) => false,
            Ok(()) => end == "completed" && self.did == *done,
            Err(Ends::Barred) => {
                // Blocks side by side roll back, and which gate was heard first is anybody's guess.
                let ends = if parent {
                    end == "completed"
                } else {
                    ["[barred]", "[renamed]"].contains(&end)
                };
                let undone =
                    |step: &String| done.iter().any(|(did, _)| *did == format!("{step}-back"));
                let taken = self
                    .taken
                    .iter()
                    .filter(|step| done.iter().any(|(did, _)| did == *step));
                let undid = !self.undoes || taken.into_iter().all(undone);
                ends && undid && done.iter().filter(acts).all(|did| self.did.contains(did))
            }
        }
    }
}

/// Whether one value of each read explains all that was done.
fn explained(
    entries: &[Entry],
    reads: &BTreeMap<String, Vec<Ids>>,
    done: &BTreeSet<Did>,
    end: (&str, bool),
) -> bool {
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
    choices.into_iter().any(|values| {
        let says = Says {
            values,
            did: BTreeSet::new(),
            undoes: !end.1,
            taken: BTreeSet::new(),
        };
        says.explains(entries, done, end)
    })
}

#[derive(Debug, Default)]
struct Found {
    completed: usize,
    /// Ended by a gate, as it should.
    barred: usize,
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
            let effects = [effect].into_iter().filter(|effect| !effect.is_empty());
            contract.effects = effects.map(str::to_owned).collect();
            contract.errors = vec!["barred".to_owned()];
            Arc::new(Part(contract, Arc::clone(&world)))
        };
        let journal: Arc<dyn RunJournal> = Arc::<SqlStore>::clone(store);
        let sql: Arc<dyn SqlGateway> = Arc::<SqlStore>::clone(store);
        let ticks: Arc<dyn Clock> = Arc::<FixedClock>::clone(&clock);
        let builder = EngineBuilder::new()
            .node(part("w/read@1", "db.read"))
            .node(part("w/take@1", "stock"))
            .node(part("w/fail@1", "mail"))
            .node(part("w/send@1", "mail"))
            .node(part("w/back@1", "stock"))
            .node(part("w/take-db@1", "db"))
            .node(part("w/copy@1", ""))
            .node(part("w/gate@1", ""))
            .only_to_show(Vec::new())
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
        let mut told = false;
        for _ in 0..8 {
            let run = self.store.get_run(&run_id).await.unwrap().unwrap();
            if run.status.has_ended() {
                return run.error.unwrap_or_else(|| run.status.as_str().to_owned());
            }
            if run.status == RunStatus::Waiting && !told {
                told = true;
                self.tell(&run_id).await;
            }
            self.clock.advance_ms(3_600_000);
            // After a wait, it is a later try that fails first.
            tokio::select! {
                _ = self.engine.resume_run(&run_id) => {}
                () = self.world.died.notified() => {}
            }
        }
        "never".to_owned()
    }

    /// Whatever a wait may ask for is there, and says what it is.
    async fn tell(&self, run_id: &str) {
        let target = SignalTarget::Run(run_id.to_owned());
        for (count, copy) in (0..4).flat_map(|count| (0..5).map(move |copy| (count, copy))) {
            let (name, once) = (format!("go-{count}"), format!("{count}-{copy}"));
            let payload = json!(count);
            let told = self.engine.signal(&target, &name, &payload, Some(&once));
            told.await.unwrap();
        }
    }

    async fn judge(&self, entries: &[Entry], at: usize, dies: bool, found: &mut Found) {
        let mut plain = None;
        for never in [false, true] {
            let kind = if at.is_multiple_of(2) { "w" } else { "p" };
            let id = format!("workflows/{kind}{at}-{never}@1");
            let end = self.ran(&id, dies).await;
            let mut all = self.world.done.lock().unwrap().clone();
            let run_id = format!("{id}-{dies}");
            let heard = self.store.taken_signals(&run_id);
            let heard = heard.await.unwrap().into_iter();
            all.extend(heard.map(|(wait, signal)| (own(Some(&wait)), signal.payload.to_string())));
            let reads = self.world.reads.lock().unwrap().clone();
            let done: BTreeSet<Did> = all.iter().cloned().collect();
            let steps: BTreeSet<&String> = done.iter().map(|(step, _)| step).collect();
            // A step cut off with its process may act again, as any does; never with something else.
            // Nor does the first write of a block count twice: one that rolled back starts over.
            let acts = |all: &mut dyn Iterator<Item = &Did>| {
                all.filter(|(step, _)| !step.ends_with("-1")).count()
            };
            let once = steps.len() == done.len()
                && (dies || acts(&mut all.iter()) == acts(&mut done.iter()));
            let code = end.split(' ').next().unwrap_or_default();
            let parent = !at.is_multiple_of(2);
            let right = match code {
                "[output_not_kept]" => never,
                code => explained(entries, &reads, &done, (code, parent)),
            };
            if !once || !right {
                let how = format!("w{at} never: {never}, dies: {dies}: {end}");
                found.wrong.push(format!(
                    "{how}\n  did {all:?}\n  read {reads:?}\n  {entries:?}"
                ));
            } else if never && end == "completed" {
                found.completed += 1;
                found.other_order += usize::from(plain.as_ref() != Some(&done));
            } else if never && code != "[output_not_kept]" {
                found.barred += 1;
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
        if (draw.fails || text.contains("Wait"))
            && ["Send", "Each", "If", "Gate", "Block", "Call"]
                .iter()
                .any(|used| text.contains(used))
        {
            drawn.push(entries);
        }
    }
    let of = |at: usize, entries: &[Entry], never: bool| {
        let mut render = Render {
            id: &format!("workflows/w{at}"),
            never,
            undoes: at.is_multiple_of(2),
            held: false,
            calls: Vec::new(),
        };
        let steps = render.all(entries);
        let own = (format!("workflows/w{at}-{never}@1"), workflow(&steps));
        (own, render.calls)
    };
    // Every other one runs as a step of a workflow that takes its failure as data.
    let calls = |id: &str| {
        let call = json!({ "name": "call", "node": id, "catch": { "as": "no" } });
        let raw = json!({ "name": "calls", "steps": [call], "result": { "ok": true } });
        (id.replace("/w", "/p"), serde_json::from_value(raw).unwrap())
    };
    let all = drawn.iter().enumerate().flat_map(|(at, entries)| {
        let both = [of(at, entries, false), of(at, entries, true)];
        both.into_iter().flat_map(move |(own, inside)| {
            // No `catch` takes the failure of a workflow with an `undo`.
            let parent = (!at.is_multiple_of(2)).then(|| calls(&own.0));
            [own].into_iter().chain(parent).chain(inside)
        })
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
    let (other, barred) = (count(|f| f.other_order), count(|f| f.barred));
    let wrong: Vec<&String> = all.iter().flat_map(|found| &found.wrong).collect();
    let of = |kind: &str| wrong.iter().filter(|one| one.contains(kind)).count();
    let (plain, never) = (of("never: false"), of("never: true"));
    let ours = |one: &&&String| one.contains("never: true") || one.contains("dies: false");
    let few = wrong.iter().filter(ours).take(4);
    let few: Vec<&str> = few.map(|one| one.as_str()).collect();
    eprintln!(
        "{completed} completed ({other} in another order of branches than the plain run), {barred} ended by a gate, {refused} refused, {never} wrong, {plain} wrong without the option"
    );
    assert_eq!(never, 0, "{}", few.join("\n"));
    assert_eq!(of("dies: false"), 0, "{}", few.join("\n"));
    assert!(completed > refused && refused > 0 && barred > 0);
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
