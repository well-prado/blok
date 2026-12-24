//! A worker that dies or hangs in the middle of requests: a `kill -9`, an endless loop past the
//! step timeout, and an error thrown outside the handler, on Node.js, Bun, Python, Go and Rust.
//! Every request in flight on that worker fails with the retryable `worker_lost`, a fresh worker
//! takes over without waiting for the next request, and nothing hangs. Each case prints how long
//! the error and the fresh worker took. Go and Rust build a worker first: `BLOK_POLYGLOT_E2E=1`.

use std::process::Command;
use std::time::{Duration, Instant};

use blok_domain::JsonSchema;
use blok_engine::{CallOptions, Engine, EngineBuilder, SqlGateway, SqlResult, SqlStatement};
use serde_json::json;
use tokio::task::JoinSet;

use super::*;
use crate::polyglot::{PolyHandler, PolyLang, prepare_poly_workers};

const HOLD: &str = "test/hold@1";
const LOOP: &str = "test/loop@1";
const STEP_TIMEOUT_MS: u64 = 300;
/// Everything settles well within this, or the test fails instead of hanging.
const DONE_WITHIN: Duration = Duration::from_secs(10);

/// A database that never answers: a request on `ctx.sql` stays in flight on its worker.
struct Never;

#[async_trait]
impl SqlGateway for Never {
    async fn run(&self, _: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        std::future::pending().await
    }

    async fn read(&self, _: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        std::future::pending().await
    }
}

const JS: &str = r#"export default async function (input, ctx) {
  const sleep = () => new Promise((resolve) => setTimeout(resolve, 60_000));
  if (input.mode === "sleep") await sleep();
  if (input.mode === "sql") await ctx.sql("SELECT 1");
  if (input.mode === "loop") for (;;) {}
  if (input.mode === "slow-first" && ctx.attempt === 1) await new Promise((resolve) => setTimeout(resolve, 1_000));
  if (input.mode === "die-first" && ctx.attempt === 1) process.kill(process.pid, "SIGKILL");
  if (input.mode === "crash") {
    setTimeout(() => { throw new Error("thrown outside the handler"); }, 0);
    await sleep();
  }
  return { pid: process.pid, stepKey: ctx.stepKey, attempt: ctx.attempt, stepStarts: ctx.stepStarts };
}
"#;

const PY: &str = r#"import os, time
def execute(inp, ctx):
    mode = inp.get("mode")
    if mode == "sleep":
        time.sleep(60)
    if mode == "loop":
        while True:
            pass
    if mode == "crash":
        raise SystemExit(3)
    return {"pid": os.getpid(), "stepKey": ctx["stepKey"], "attempt": ctx["attempt"], "stepStarts": ctx["stepStarts"]}
"#;

const GO: &str = r#"package faults

import (
	"os"
	"time"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	switch input["mode"] {
	case "sleep":
		time.Sleep(time.Minute)
	case "sql":
		if _, err := blok.Sql(ctx, "SELECT 1"); err != nil {
			return nil, err
		}
	case "loop":
		for {
		}
	case "crash":
		go func() { panic("thrown outside the handler") }()
		time.Sleep(time.Minute)
	}
	return map[string]any{"pid": os.Getpid(), "stepKey": ctx["stepKey"], "attempt": ctx["attempt"], "stepStarts": ctx["stepStarts"]}, nil
}
"#;

const RUST: &str = r#"use serde_json::{json, Value};
use std::time::Duration;

/// An output that cannot be written in mode `bad-output`: its `Serialize` panics past the
/// handler's own catch.
pub struct Out(Value);

impl Serialize for Out {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0["mode"] == "bad-output" {
            panic!("the output cannot be written");
        }
        self.0.serialize(s)
    }
}

pub fn execute(input: Value, ctx: Value) -> Result<Out, NodeError> {
    match input["mode"].as_str() {
        Some("sleep") => std::thread::sleep(Duration::from_secs(60)),
        Some("sql") => {
            sql("SELECT 1", Value::Null)?;
        }
        Some("loop") => loop {
            std::hint::spin_loop();
        },
        Some("crash") => {
            std::thread::spawn(|| std::process::abort());
            std::thread::sleep(Duration::from_secs(60));
        }
        _ => {}
    }
    Ok(Out(json!({ "pid": std::process::id(), "mode": input["mode"], "stepKey": ctx["stepKey"], "attempt": ctx["attempt"], "stepStarts": ctx["stepStarts"] })))
}
"#;

/// One language's worker, with the requests that stay in flight on it beside the failing one:
/// a concurrent worker (ADR 0025) takes them; a one-at-a-time worker takes none.
struct Lang {
    name: &'static str,
    launch: Arc<WorkerLaunch>,
    path: PathBuf,
    holds: &'static [&'static str],
}

fn source(name: &str, file: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-faults-{name}"));
    let node_dir = dir.join("nodes/v1/faults");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join("faults.contract.json"), "{}").unwrap();
    let path = node_dir.join(file);
    std::fs::write(&path, body).unwrap();
    path
}

/// One process at most, so every request lands on the worker the test breaks.
fn single(mut launch: WorkerLaunch) -> Arc<WorkerLaunch> {
    launch.max_processes = Some(1);
    Arc::new(launch)
}

fn scripted(kind: LocalWorkerKind, holds: &'static [&'static str]) -> Lang {
    let (name, file, body) = match kind {
        LocalWorkerKind::NodeJs => ("node", "faults.mjs", JS),
        LocalWorkerKind::Bun => ("bun", "faults.mjs", JS),
        LocalWorkerKind::Python3 => ("python", "faults.py", PY),
    };
    Lang {
        name,
        launch: single(kind.launch()),
        path: source(name, file, body),
        holds,
    }
}

/// A compiled worker, or `None` (skipped) unless `BLOK_POLYGLOT_E2E=1`; a language that
/// `BLOK_POLYGLOT_REQUIRE` names fails instead of skipping.
async fn compiled(lang: PolyLang, holds: &'static [&'static str]) -> Option<Lang> {
    if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        assert!(
            !crate::polyglot::polyglot_required(lang.slug()),
            "{} is required by BLOK_POLYGLOT_REQUIRE but BLOK_POLYGLOT_E2E=1 is not set",
            lang.slug()
        );
        eprintln!("skip {}: set BLOK_POLYGLOT_E2E=1", lang.slug());
        return None;
    }
    let (file, body) = match lang {
        PolyLang::Go => ("faults.go", GO),
        _ => ("faults.rs", RUST),
    };
    let path = source(lang.slug(), file, body);
    let project = path.ancestors().nth(4).unwrap().to_owned();
    let handler = PolyHandler {
        lang,
        node_id: HOLD.to_owned(),
        path: path.clone(),
        types: None,
    };
    let workers = prepare_poly_workers(&project, &[handler]).await;
    let Some(Ok(launch)) = workers.get(&lang) else {
        panic!(
            "{} worker failed to build: {:?}",
            lang.slug(),
            workers.get(&lang)
        );
    };
    Some(Lang {
        name: lang.slug(),
        launch: single((**launch).clone()),
        path,
        holds,
    })
}

fn node(
    lang: &Lang,
    pool: &Arc<LocalWorkerPool>,
    id: &str,
    timeout_ms: Option<u64>,
) -> Arc<dyn NodeHandler> {
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new(id, open(), open());
    contract.effects.push("db".to_owned());
    contract.timeout_ms = timeout_ms;
    let (launch, path) = (Arc::clone(&lang.launch), lang.path.clone());
    Arc::new(LocalScriptNodeHandler::new(
        contract,
        launch,
        path,
        Arc::clone(pool),
    ))
}

/// A database that answers after a while.
struct Slow(Duration);

#[async_trait]
impl SqlGateway for Slow {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        tokio::time::sleep(self.0).await;
        Ok(vec![SqlResult::default(); statements.len()])
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

/// `HOLD` has no step timeout; `LOOP` runs the same handler with one.
fn engine(lang: &Lang, pool: &Arc<LocalWorkerPool>) -> Arc<Engine> {
    engine_on(lang, pool, Arc::new(Never))
}

fn engine_on(lang: &Lang, pool: &Arc<LocalWorkerPool>, db: Arc<dyn SqlGateway>) -> Arc<Engine> {
    let (engine, _) = EngineBuilder::new()
        .sql(db)
        .node(node(lang, pool, HOLD, None))
        .node(node(lang, pool, LOOP, Some(STEP_TIMEOUT_MS)))
        .build()
        .unwrap();
    Arc::new(engine)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Kill,
    Loop,
    Crash,
}

type Outcomes = JoinSet<(String, Result<Value, BlokError>, Duration)>;

fn start(
    calls: &mut Outcomes,
    engine: &Arc<Engine>,
    node_id: &'static str,
    mode: &str,
    t0: Instant,
) {
    let (engine, mode) = (Arc::clone(engine), mode.to_owned());
    calls.spawn(async move {
        let out = engine.call(node_id, json!({ "mode": mode })).await;
        (mode, out, t0.elapsed())
    });
}

/// Waits for every request on the broken worker: the looping one ends with the engine's
/// `timeout`, every other with `worker_lost`, all retryable. Returns when each ended.
async fn settle(mut calls: Outcomes, lang: &str, fault: Fault, broke: Duration) -> Vec<String> {
    let mut errors = Vec::new();
    loop {
        let next = tokio::time::timeout(DONE_WITHIN, calls.join_next()).await;
        let Some(done) = next.unwrap_or_else(|_| panic!("{lang} {fault:?}: a request hung")) else {
            return errors;
        };
        let (mode, out, at) = done.unwrap();
        let err = out.expect_err("a request on the broken worker cannot succeed");
        let want = if mode == "loop" {
            "timeout"
        } else {
            CODE_WORKER_LOST
        };
        assert_eq!(err.code, want, "{lang} {fault:?} {mode}: {err}");
        assert!(err.retryable, "{lang} {fault:?} {mode}: {err}");
        errors.push(format!(
            "{mode} {} ms",
            at.saturating_sub(broke).as_millis()
        ));
    }
}

/// Breaks the worker the way `fault` says while `lang.holds` are in flight on it, and checks
/// that every request ends with the right error and a fresh worker is up.
async fn breaks(lang: &Lang, fault: Fault) {
    let pool = Arc::new(LocalWorkerPool::new());
    let engine = engine(lang, &pool);
    let step = CallOptions {
        run_id: Some("run_faults".to_owned()),
        key: Some("hold".to_owned()),
        ..CallOptions::default()
    };
    let first = engine
        .call_with_options(HOLD, json!({ "mode": "pid" }), step)
        .await
        .unwrap();
    assert_eq!(
        first["stepKey"], "run_faults:hold",
        "{} reads ctx.stepKey",
        lang.name
    );
    assert_eq!(first["attempt"], 1, "{} reads ctx.attempt", lang.name);
    assert_eq!(first["stepStarts"], 1, "{} reads ctx.stepStarts", lang.name);
    let pid = u32::try_from(first["pid"].as_u64().unwrap()).unwrap();
    let workers = pool.worker_for(&lang.launch).await;

    let t0 = Instant::now();
    let mut calls = JoinSet::new();
    for mode in holds(lang, fault) {
        start(&mut calls, &engine, HOLD, mode, t0);
    }
    if fault == Fault::Kill {
        // A Rust worker takes the blocking `sleep` only beside requests already waiting on the
        // host (ADR 0025): sent first, it would hold the worker's one free thread from them.
        sent(&workers, calls.len(), lang.name).await;
        start(&mut calls, &engine, HOLD, "sleep", t0);
    }
    // A request still queued when the worker breaks would rightly go to the fresh one.
    sent(&workers, calls.len(), lang.name).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // From when the signal is sent, or the failing request starts.
    let mut broke = t0.elapsed();
    match fault {
        Fault::Kill => {
            let killed = Command::new("kill").args(["-9", &pid.to_string()]).status();
            assert!(killed.unwrap().success());
            broke = t0.elapsed();
        }
        Fault::Loop => start(&mut calls, &engine, LOOP, "loop", t0),
        Fault::Crash => start(&mut calls, &engine, HOLD, "crash", t0),
    }

    let errors = settle(calls, lang.name, fault, broke).await;

    let fresh = fresh_worker(&workers, pid, t0).await.unwrap_or_else(|| {
        panic!(
            "{} {fault:?}: no fresh worker replaced pid {pid}",
            lang.name
        )
    });
    let next = engine.call(HOLD, json!({ "mode": "pid" })).await.unwrap();
    assert_ne!(
        next["pid"], first["pid"],
        "{} {fault:?}: a fresh worker serves",
        lang.name
    );
    eprintln!(
        "{} {fault:?}: errors after {}; fresh worker {} ms after the fault",
        lang.name,
        errors.join(", "),
        fresh.saturating_sub(broke).as_millis()
    );
}

/// The requests in flight beside the fault. A Go worker still answers beside a goroutine looping
/// past its timeout: it is retired once the requests beside the loop are done, so here none are.
fn holds(lang: &Lang, fault: Fault) -> &'static [&'static str] {
    if fault == Fault::Loop && lang.name == "go" {
        &[]
    } else {
        lang.holds
    }
}

/// Waits until the worker was sent `want` requests.
async fn sent(workers: &PersistentLocalWorker, want: usize, lang: &str) {
    let t = Instant::now();
    while workers.in_flight() < want {
        assert!(
            t.elapsed() < DONE_WITHIN,
            "{lang}: {want} requests never reached the worker"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// When, since `t0`, a worker other than `dead` had answered its probe.
async fn fresh_worker(workers: &PersistentLocalWorker, dead: u32, t0: Instant) -> Option<Duration> {
    let t = Instant::now();
    while t.elapsed() < DONE_WITHIN {
        if workers.ready_pids().iter().any(|p| *p != dead) {
            return Some(t0.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    None
}

async fn every_fault(lang: Option<Lang>) {
    let Some(lang) = lang else { return };
    for fault in [Fault::Kill, Fault::Loop, Fault::Crash] {
        breaks(&lang, fault).await;
    }
    a_hung_worker_takes_no_new_request(&lang).await;
}

/// BLOK-183 and BLOK-182: the moment a request loops past its step timeout, its worker takes no
/// new request: the next one is served by a fresh worker well before the hung one is killed, and
/// the hung one is killed (no process left spinning) once its grace is over.
async fn a_hung_worker_takes_no_new_request(lang: &Lang) {
    let pool = Arc::new(LocalWorkerPool::new());
    let engine = engine(lang, &pool);
    let pid = engine.call(HOLD, json!({ "mode": "pid" })).await.unwrap()["pid"].clone();
    let looped = engine.call(LOOP, json!({ "mode": "loop" })).await;
    assert_eq!(looped.unwrap_err().code, "timeout", "{}", lang.name);
    let t0 = Instant::now();
    let next = tokio::time::timeout(
        Duration::from_millis(1500),
        engine.call(HOLD, json!({ "mode": "pid" })),
    );
    let next = next
        .await
        .unwrap_or_else(|_| panic!("{}: the next request waited on the hung worker", lang.name))
        .unwrap();
    assert_ne!(next["pid"], pid, "{}: a fresh worker serves", lang.name);
    let served = t0.elapsed();
    let hung = u32::try_from(pid.as_u64().unwrap()).unwrap();
    while running(hung) {
        assert!(
            t0.elapsed() < DONE_WITHIN,
            "{}: the hung worker pid {hung} is still running",
            lang.name
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    eprintln!(
        "{}: hung worker: next request served in {} ms, the worker gone after {} ms",
        lang.name,
        served.as_millis(),
        t0.elapsed().as_millis()
    );
}

/// Whether `pid` is a live process (a zombie is not), from `/proc`.
pub(super) fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z'))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodejs_worker_faults() {
    every_fault(Some(scripted(LocalWorkerKind::NodeJs, &["sleep", "sql"]))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bun_worker_faults() {
    every_fault(Some(scripted(LocalWorkerKind::Bun, &["sleep", "sql"]))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_worker_faults() {
    every_fault(Some(scripted(LocalWorkerKind::Python3, &[]))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn go_worker_faults() {
    every_fault(compiled(PolyLang::Go, &["sleep", "sql"]).await).await;
}

/// A Rust worker takes another request only while each of its own waits on a call (ADR 0025).
/// A panic past the handler's catch (its output's `Serialize`) fails that request alone: the
/// thread that ran it lives on, so the request never hangs and the worker keeps serving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rust_worker_faults() {
    let Some(lang) = compiled(PolyLang::Rust, &["sql", "sql"]).await else {
        return;
    };
    let pool = Arc::new(LocalWorkerPool::new());
    let engine = engine(&lang, &pool);
    let pid = engine.call(HOLD, json!({ "mode": "pid" })).await.unwrap()["pid"].clone();
    for _ in 0..3 {
        let bad = tokio::time::timeout(
            DONE_WITHIN,
            engine.call(HOLD, json!({ "mode": "bad-output" })),
        );
        let err = bad.await.expect("the request hung").unwrap_err();
        assert!(
            err.message.contains("the output cannot be written"),
            "{err}"
        );
    }
    let after = engine.call(HOLD, json!({ "mode": "pid" })).await.unwrap();
    assert_eq!(after["pid"], pid, "the worker survives");
    a_thread_stuck_past_its_timeout_is_killed_though_others_answer(&lang).await;
    every_fault(Some(lang)).await;
}

/// A Rust request looping past its step timeout holds its thread, and with it the worker, for
/// good: the worker is killed after the grace even though a request beside it answered meanwhile.
async fn a_thread_stuck_past_its_timeout_is_killed_though_others_answer(lang: &Lang) {
    let pool = Arc::new(LocalWorkerPool::new());
    let engine = engine_on(lang, &pool, Arc::new(Slow(Duration::from_secs(1))));
    let pid = engine.call(HOLD, json!({ "mode": "pid" })).await.unwrap()["pid"].clone();
    let answering = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.call(HOLD, json!({ "mode": "sql" })).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let looped = engine
        .call(LOOP, json!({ "mode": "loop" }))
        .await
        .unwrap_err();
    assert_eq!(looped.code, "timeout");
    let answered = answering.await.unwrap().unwrap();
    assert_eq!(
        answered["pid"], pid,
        "the request beside the loop answered on the same worker"
    );
    let next = tokio::time::timeout(DONE_WITHIN, engine.call(HOLD, json!({ "mode": "pid" })));
    let next = next
        .await
        .expect("the stuck worker was never replaced")
        .unwrap();
    assert_ne!(next["pid"], pid, "a fresh worker took over");
}

const CHARGE: &str = r#"import { appendFileSync, readFileSync } from "node:fs";

// A charge whose worker dies on its first attempt, after the PSP got the request: the retry must
// send the PSP the same idempotency key.
export default async function (input, ctx) {
  appendFileSync(input.log, `${ctx.stepKey} ${ctx.attempt}\n`);
  if (readFileSync(input.log, "utf8").trim().split("\n").length === 1) process.kill(process.pid, "SIGKILL");
  return { idempotencyKey: ctx.stepKey, attempt: ctx.attempt, stepStarts: ctx.stepStarts };
}
"#;

/// PAG-5: a durable run whose step's worker dies mid-charge is retried, and the step sees the
/// same `ctx.stepKey` again, so a PSP given it as the idempotency key charges once; `ctx.attempt`
/// tells the retry from the first try.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_durable_retry_after_a_worker_death_keeps_the_step_key() {
    let (engine, clock, log) = charge_engine("charge");
    let err = first_charge(&engine, "run_pay_1").await;
    assert_eq!(err.code, blok_engine::CODE_RUN_RETRYING, "{err}");
    clock.advance_ms(3_000);
    let retried = engine.process_claimed(10).await.unwrap();
    assert_eq!(retried.len(), 1, "the run is retried");
    let output = retried[0].1.as_ref().unwrap();
    assert_eq!(output["idempotencyKey"], "run_pay_1:charge");
    assert_eq!(output["attempt"], 2, "the retry knows it is one");
    assert_eq!(output["stepStarts"], 2, "the charge began before the crash");
    let keys = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        keys, "run_pay_1:charge 1\nrun_pay_1:charge 2\n",
        "both attempts sent one key"
    );
}

/// A run resumed by hand (`resume_run`) after its worker died runs its step as attempt 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manual_resume_after_a_worker_death_is_the_next_attempt() {
    let (engine, _, log) = charge_engine("charge-resume");
    first_charge(&engine, "run_pay_2").await;
    let output = engine.resume_run("run_pay_2").await.unwrap();
    assert_eq!(output["attempt"], 2, "the resume knows it is one");
    let keys = std::fs::read_to_string(&log).unwrap();
    assert_eq!(keys, "run_pay_2:charge 1\nrun_pay_2:charge 2\n");
}

/// BLOK-308: a worker lost because the process is stopping hands the run on, even on its last
/// attempt; lost for another reason, or with a single attempt allowed, the run ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_lost_to_the_stop_of_its_process_does_not_end_the_run() {
    let last_attempt = async |name: &str, attempts: u32, stop: bool| {
        let (engine, _, log) = charge_engine(name);
        let run = || CallOptions {
            run_id: Some("job:1".to_owned()),
            caller_retries: Some(attempts),
            ..CallOptions::default()
        };
        for _ in 1..attempts {
            let call = engine.call_with_options("workflows/pay@1", json!({}), run());
            let err = call.await.unwrap_err();
            assert_eq!(err.code, blok_engine::CODE_RUN_RETRYING, "{err}");
            // Its worker dies on every attempt.
            std::fs::write(&log, "").unwrap();
        }
        // The signal reaches the worker first, then the host.
        let call = engine.call_with_options("workflows/pay@1", json!({}), run());
        let signal = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if stop {
                engine.stopping();
            }
        };
        tokio::join!(call, signal).0.unwrap_err().code
    };
    let handed_on = last_attempt("charge-stop", 2, true).await;
    assert_eq!(handed_on, blok_engine::CODE_RUN_RETRYING);
    assert_eq!(
        last_attempt("charge-crash", 2, false).await,
        CODE_WORKER_LOST
    );
    assert_eq!(last_attempt("charge-once", 1, true).await, CODE_WORKER_LOST);
}

/// The `pay` workflow's engine, its clock, and the log its charge writes each attempt to.
fn charge_engine(name: &str) -> (Engine, Arc<blok_engine::FixedClock>, PathBuf) {
    let path = source(name, "charge.mjs", CHARGE);
    let log = path.with_file_name("charges.log");
    std::fs::write(&log, "").unwrap();
    let input = BTreeMap::from([("log".to_owned(), JsonSchema::kind("string"))]);
    let output = JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("pay/charge@1", JsonSchema::object(input, vec![]), output);
    contract.effects.push("network".to_owned());
    let launch = single(LocalWorkerKind::NodeJs.launch());
    let pool = Arc::new(LocalWorkerPool::new());
    let charge = LocalScriptNodeHandler::new(contract, launch, path, pool);
    let workflow: blok_domain::Workflow = serde_json::from_value(json!({
        "name": "pay",
        "steps": [{ "name": "charge", "node": "pay/charge@1", "inputs": { "log": log } }],
        "result": {
            "idempotencyKey": "${charge.idempotencyKey}",
            "attempt": "${charge.attempt}",
            "stepStarts": "${charge.stepStarts}"
        }
    }))
    .unwrap();
    let clock = Arc::new(blok_engine::FixedClock::new(1_000_000));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(charge))
        .workflow("workflows/pay@1", workflow)
        .clock(Arc::clone(&clock) as Arc<dyn blok_engine::Clock>)
        .journal(Arc::new(blok_store_memory::MemoryStore::new()))
        .build()
        .unwrap();
    (engine, clock, log)
}

/// Starts run `run_id`, whose worker dies in the charge: the run is released for a retry.
async fn first_charge(engine: &Engine, run_id: &str) -> BlokError {
    let run = CallOptions {
        run_id: Some(run_id.to_owned()),
        ..CallOptions::default()
    };
    let err = engine
        .call_with_options("workflows/pay@1", json!({}), run)
        .await
        .unwrap_err();
    let cause = err.extra.as_ref().and_then(|e| e.details.as_ref());
    assert_eq!(
        cause.map(|d| &d["cause"]),
        Some(&json!(CODE_WORKER_LOST)),
        "{err}"
    );
    err
}

/// An idempotent step retried in-process, after its timeout or its worker's death (`worker_lost`),
/// runs again as attempt 2, with the same step key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_in_process_retry_sees_the_next_attempt() {
    let lang = scripted(LocalWorkerKind::NodeJs, &[]);
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("test/retry@1", open(), open());
    (contract.idempotent, contract.retries) = (true, Some(1));
    contract.timeout_ms = Some(STEP_TIMEOUT_MS);
    let pool = Arc::new(LocalWorkerPool::new());
    let retry = LocalScriptNodeHandler::new(contract, lang.launch, lang.path, pool);
    let (engine, _) = EngineBuilder::new().node(Arc::new(retry)).build().unwrap();
    let step = CallOptions {
        run_id: Some("run_retry".to_owned()),
        key: Some("retry".to_owned()),
        ..CallOptions::default()
    };
    for mode in ["slow-first", "die-first"] {
        let out = engine
            .call_with_options("test/retry@1", json!({ "mode": mode }), step.clone())
            .await
            .unwrap_or_else(|err| panic!("{mode}: {err}"));
        assert_eq!(out["attempt"], 2, "{mode}: the failed try was attempt 1");
        assert_eq!(
            out["stepStarts"], 2,
            "{mode}: the failed try was a start too"
        );
        assert_eq!(out["stepKey"], "run_retry:retry", "{mode}");
    }
}
