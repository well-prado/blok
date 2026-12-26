//! End-to-end proof that every polyglot language runs node handlers on one persistent worker:
//! output, `ctx.nodeId`, `ctx.stepKey` (`<runId>:<step>`, PAG-5), `ctx.attempt` and `ctx.now` (the
//! fixed instant of the call, BLOK-189) round-trip, `ctx.sql` (ADR 0020) reaches the host database and its
//! failure keeps the `sql_error` code, a declared business error keeps its code, user stdout never
//! corrupts the protocol, and the worker PID survives the errors.
//!
//! Interpreted languages (Ruby, PHP, Elixir) run whenever their toolchain is installed. Compiled
//! ones (Go, Rust, Swift, Java, Kotlin, C#, Dart) build a worker first and run only with
//! `BLOK_POLYGLOT_E2E=1`. A skipped language prints `skip <lang>`; with
//! `BLOK_POLYGLOT_REQUIRE=all` (or a comma list such as `go,java`) it fails instead.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{
    CODE_SQL_EXPECT_FAILED, CallOptions, Engine, EngineBuilder, NodeContext, NoopLogger,
    SqlGateway, SqlResult, SqlStatement,
};
use blok_store_sql::SqlStore;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, POLYGLOT_REQUIRE_ENV, PersistentLocalWorker,
    PolyHandler, PolyLang, discover_poly_handler, polyglot_required, prepare_poly_workers,
};
use serde_json::json;

const NODE_ID: &str = "demo/greet@1";
/// The instant every call fixes (2026-01-01T00:00:00Z): each handler answers it as `now`.
const NOW_MS: u64 = 1_767_225_600_000;

fn toolchain_ready(probes: &[(&str, &str)]) -> bool {
    probes.iter().all(|(name, arg)| {
        let key = format!("BLOK_{}_BIN", name.to_ascii_uppercase());
        let bin = std::env::var(key).unwrap_or_else(|_| (*name).to_owned());
        std::process::Command::new(bin)
            .arg(arg)
            .output()
            .is_ok_and(|out| out.status.success())
    })
}

/// Reports `lang` as skipped, or fails when `BLOK_POLYGLOT_REQUIRE` names it.
fn skip(lang: &str, why: &str) {
    assert!(
        !polyglot_required(lang),
        "{lang} is required by {POLYGLOT_REQUIRE_ENV} but {why}"
    );
    eprintln!("skip {lang}: {why}");
}

const COMPILED_OFF: &str = "compiled workers are off (set BLOK_POLYGLOT_E2E=1)";

fn compiled_on() -> bool {
    std::env::var("BLOK_POLYGLOT_E2E").as_deref() == Ok("1")
}

#[test]
fn polyglot_require_names_only_known_languages() {
    let list = std::env::var(POLYGLOT_REQUIRE_ENV).unwrap_or_default();
    for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        assert!(
            entry == "all" || PolyLang::parse(entry).is_some(),
            "{POLYGLOT_REQUIRE_ENV}: unknown language `{entry}` (use `all` or slugs such as go,java)"
        );
    }
}

fn contract(id: &str) -> NodeContract {
    let mut input = BTreeMap::new();
    input.insert("name".to_owned(), JsonSchema::kind("string"));
    let mut output = BTreeMap::new();
    output.insert("greeting".to_owned(), JsonSchema::kind("string"));
    output.insert("node".to_owned(), JsonSchema::kind("string"));
    output.insert("pid".to_owned(), JsonSchema::kind("integer"));
    output.insert("stepKey".to_owned(), JsonSchema::kind("string"));
    output.insert("attempt".to_owned(), JsonSchema::kind("integer"));
    output.insert("now".to_owned(), JsonSchema::kind("integer"));
    let mut contract = NodeContract::new(
        id,
        JsonSchema::object(input, vec!["name".to_owned()]),
        JsonSchema::object(
            output,
            vec!["greeting".to_owned(), "node".to_owned(), "pid".to_owned()],
        )
        .closed(),
    );
    contract.errors.push("forbidden_name".to_owned());
    contract.errors.push("sql_error".to_owned());
    contract.errors.push("rate_limited".to_owned());
    contract.retryable.push("rate_limited".to_owned());
    contract.errors.push(CODE_SQL_EXPECT_FAILED.to_owned());
    contract.effects.push("db".to_owned());
    contract
}

static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

async fn exercise(
    lang: PolyLang,
    file: &str,
    source: &str,
    probes: &[(&str, &str)],
    compiled: bool,
) {
    exercise_node(lang, file, source, probes, compiled, false).await;
}

/// `exercise`, for a handler written with the language's `blok` API: name `wait` raises
/// `rate_limited` saying the service asked for 7 s, which must reach the host (BLOK-266).
async fn exercise_api(
    lang: PolyLang,
    file: &str,
    source: &str,
    probes: &[(&str, &str)],
    compiled: bool,
) {
    exercise_node(lang, file, source, probes, compiled, true).await;
}

async fn exercise_node(
    lang: PolyLang,
    file: &str,
    source: &str,
    probes: &[(&str, &str)],
    compiled: bool,
    waits: bool,
) {
    if compiled && !compiled_on() {
        skip(lang.slug(), COMPILED_OFF);
        return;
    }
    if !toolchain_ready(probes) {
        let tools: Vec<&str> = probes.iter().map(|(name, _)| *name).collect();
        skip(
            lang.slug(),
            &format!("its toolchain is not installed ({})", tools.join(", ")),
        );
        return;
    }
    // Each call its own folder: a language's old-style and API handlers build side by side.
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "blok-poly-{}-{}-{call}",
        lang.slug(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/greet");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join("greet.contract.json"), "{}").unwrap();
    std::fs::write(node_dir.join(file), source).unwrap();
    let (found, path) = discover_poly_handler(&node_dir.join("greet.contract.json")).unwrap();
    assert_eq!(found, lang);

    let handlers = [PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path: path.clone(),
        types: None,
    }];
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let launch = match workers.get(&lang) {
        Some(Ok(launch)) => Arc::clone(launch),
        Some(Err(err)) => panic!("{} worker failed to prepare: {err}", lang.slug()),
        None => panic!("{} worker missing", lang.slug()),
    };
    if compiled {
        let started = Instant::now();
        let again = prepare_poly_workers(&dir, &handlers).await;
        assert!(matches!(again.get(&lang), Some(Ok(_))));
        assert!(
            started.elapsed().as_secs() < 5,
            "an unchanged {} build must be cached",
            lang.slug()
        );
    }

    let pool = Arc::new(LocalWorkerPool::new());
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let (engine, _) = EngineBuilder::new()
        .sql(store as Arc<dyn SqlGateway>)
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract(NODE_ID),
            launch,
            path,
            pool,
        )))
        .build()
        .unwrap();
    prove_calls(&engine, lang).await;
    if waits {
        prove_wait(&engine, lang).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Calls the node as step `greet` of run `run_e2e`.
async fn step(engine: &Engine, name: &str) -> Result<serde_json::Value, BlokError> {
    let options = CallOptions {
        run_id: Some("run_e2e".to_owned()),
        key: Some("greet".to_owned()),
        now_ms: Some(NOW_MS),
        ..CallOptions::default()
    };
    engine
        .call_with_options(NODE_ID, json!({ "name": name }), options)
        .await
}

/// Output, `ctx.nodeId`, `ctx.stepKey`, `ctx.sql`, both error kinds, and one worker serving every
/// call.
async fn prove_calls(engine: &Engine, lang: PolyLang) {
    let first = step(engine, "Ada").await.unwrap();
    assert_eq!(first["greeting"], "Hello, Ada!", "{} output", lang.slug());
    assert_eq!(first["node"], NODE_ID, "{} ctx.nodeId", lang.slug());
    assert_eq!(
        first["stepKey"],
        "run_e2e:greet",
        "{} ctx.stepKey",
        lang.slug()
    );
    assert_eq!(first["attempt"], 1, "{} ctx.attempt", lang.slug());
    assert_eq!(first["now"], NOW_MS, "{} ctx.now", lang.slug());
    let err = step(engine, "bad").await.unwrap_err();
    assert_eq!(
        err.code,
        "forbidden_name",
        "{} business error: {err}",
        lang.slug()
    );
    assert!(
        err.message.contains("forbidden name"),
        "{} business error message: {}",
        lang.slug(),
        err.message
    );
    let err = step(engine, "sql").await.unwrap_err();
    assert_eq!(
        err.code,
        "sql_error",
        "{} ctx.sql error: {err}",
        lang.slug()
    );
    // ADR 0027: `expect` reaches the host as written and its failure keeps its own code.
    let err = step(engine, "expect").await.unwrap_err();
    assert_eq!(
        err.code,
        CODE_SQL_EXPECT_FAILED,
        "{} ctx.sql expect: {err}",
        lang.slug()
    );
    let after = step(engine, "Grace").await.unwrap();
    assert_eq!(after["greeting"], "Hello, Grace!");
    assert_eq!(
        first["pid"],
        after["pid"],
        "{} worker must survive and be reused",
        lang.slug()
    );
}

/// A retryable error carries the wait and the details the handler gave it; an error without them carries none.
async fn prove_wait(engine: &Engine, lang: PolyLang) {
    let err = step(engine, "wait").await.unwrap_err();
    assert_eq!(err.code, "rate_limited", "{} wait: {err}", lang.slug());
    assert_eq!(
        err.retry_after_ms(),
        Some(7000),
        "{} must hand the host the wait its error carries",
        lang.slug()
    );
    // BLOK-395: and what the handler knows of it, `${error.details}` in the workflow.
    let details = err.extra.and_then(|extra| extra.details);
    let said = json!({ "status": 429, "retryAfterMs": 7000 });
    assert_eq!(details, Some(said), "{} details", lang.slug());
    let err = step(engine, "bad").await.unwrap_err();
    assert_eq!(err.retry_after_ms(), None, "{} no wait", lang.slug());
    assert!(
        err.extra.is_none_or(|e| e.details.is_none()),
        "{} no details",
        lang.slug()
    );
}

#[tokio::test]
async fn ruby_handler_runs_on_persistent_worker() {
    let src = r#"
def execute(input, ctx)
  puts "ruby debug log must go to stderr"
  raise BlokError.new("forbidden_name", "forbidden name") if input["name"] == "bad"
  raise BlokError.new("rate_limited", "busy", retry_after_ms: 7000, details: { status: 429 }) if input["name"] == "wait"
  ctx["sql"].call([{ "sql" => "SELECT 1" }, { "sql" => "SELECT nope FROM missing_table" }]) if input["name"] == "sql"
  ctx["sql"].call([{ "sql" => "SELECT 1", "expect" => { "rows" => 2 } }]) if input["name"] == "expect"
  greeting = ctx["sql"].call("SELECT 'Hello, ' || $1 || '!' AS greeting", [input["name"]])["rows"][0]["greeting"]
  { "greeting" => greeting, "node" => ctx["nodeId"], "pid" => Process.pid, "stepKey" => ctx["stepKey"], "attempt" => ctx["attempt"], "now" => ctx["now"] }
end
"#;
    exercise_api(
        PolyLang::Ruby,
        "greet.rb",
        src,
        &[("ruby", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn php_handler_runs_on_persistent_worker() {
    let src = r#"<?php
return function (array $input, array $ctx) {
    echo "php debug log must go to stderr\n";
    if (($input['name'] ?? '') === 'bad') {
        throw new BlokError('forbidden_name', 'forbidden name');
    }
    if ($input['name'] === 'wait') {
        throw new BlokError('rate_limited', 'busy', retryAfterMs: 7000, details: ['status' => 429]);
    }
    if ($input['name'] === 'sql') {
        $ctx['sql']([['sql' => 'SELECT 1'], ['sql' => 'SELECT nope FROM missing_table']]);
    }
    if ($input['name'] === 'expect') {
        $ctx['sql']([['sql' => 'SELECT 1', 'expect' => ['rows' => 2]]]);
    }
    $greeting = $ctx['sql']("SELECT 'Hello, ' || \$1 || '!' AS greeting", [$input['name']])['rows'][0]['greeting'];
    return ['greeting' => $greeting, 'node' => $ctx['nodeId'], 'pid' => getmypid(), 'stepKey' => $ctx['stepKey'], 'attempt' => $ctx['attempt'], 'now' => $ctx['now']];
};
"#;
    exercise_api(
        PolyLang::Php,
        "greet.php",
        src,
        &[("php", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn elixir_handler_runs_on_persistent_worker() {
    let src = r#"
defmodule Greet do
  def execute(input, ctx) do
    IO.puts("elixir debug log must go to stderr")
    if input["name"] == "bad", do: raise(Blok.Error, code: "forbidden_name", message: "forbidden name")
    if input["name"] == "sql", do: ctx["sql"].([%{"sql" => "SELECT 1"}, %{"sql" => "SELECT nope FROM missing_table"}], [])
    if input["name"] == "expect", do: ctx["sql"].([%{"sql" => "SELECT 1", "expect" => %{"rows" => 2}}], [])
    [row] = ctx["sql"].("SELECT 'Hello, ' || $1 || '!' AS greeting", [input["name"]])["rows"]
    %{"greeting" => row["greeting"], "node" => ctx["nodeId"], "pid" => String.to_integer(System.pid()), "stepKey" => ctx["stepKey"], "attempt" => ctx["attempt"], "now" => ctx["now"]}
  end
end
"#;
    exercise(
        PolyLang::Elixir,
        "greet.ex",
        src,
        &[("elixir", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn go_handler_runs_on_persistent_worker() {
    let src = r#"package greet

import (
	"fmt"
	"os"
)

type nodeError struct{ code, msg string }

func (e nodeError) Error() string { return e.msg }
func (e nodeError) Code() string  { return e.code }

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	fmt.Println("go debug log must go to stderr")
	name, _ := input["name"].(string)
	if name == "bad" {
		return nil, nodeError{"forbidden_name", "forbidden name"}
	}
	sql := ctx["sql"].(func(any, ...any) (any, error))
	if name == "sql" {
		_, err := sql([]map[string]any{{"sql": "SELECT 1"}, {"sql": "SELECT nope FROM missing_table"}})
		return nil, err
	}
	if name == "expect" {
		_, err := sql([]map[string]any{{"sql": "SELECT 1", "expect": map[string]any{"rows": 2}}})
		return nil, err
	}
	res, err := sql(`SELECT 'Hello, ' || $1 || '!' AS greeting`, name)
	if err != nil {
		return nil, err
	}
	greeting := res.(map[string]any)["rows"].([]any)[0].(map[string]any)["greeting"]
	return map[string]any{"greeting": greeting, "node": ctx["nodeId"], "pid": os.Getpid(), "stepKey": ctx["stepKey"], "attempt": ctx["attempt"], "now": ctx["now"]}, nil
}
"#;
    exercise(PolyLang::Go, "greet.go", src, &[("go", "version")], true).await;
}

#[tokio::test]
async fn rust_handler_runs_on_persistent_worker() {
    let src = r#"use serde_json::{json, Value};

pub fn execute(input: Value, ctx: Value) -> Result<Value, NodeError> {
    println!("rust debug log must go to stderr");
    let name = input["name"].as_str().unwrap_or_default();
    if name == "bad" {
        return Err(NodeError::new("forbidden_name", "forbidden name"));
    }
    if name == "sql" {
        sql(json!([{ "sql": "SELECT 1" }, { "sql": "SELECT nope FROM missing_table" }]), Value::Null)?;
    }
    if name == "expect" {
        sql(json!([{ "sql": "SELECT 1", "expect": { "rows": 2 } }]), Value::Null)?;
    }
    let res = sql("SELECT 'Hello, ' || $1 || '!' AS greeting", json!([name]))?;
    Ok(json!({ "greeting": res["rows"][0]["greeting"], "node": ctx["nodeId"], "pid": std::process::id(), "stepKey": ctx["stepKey"], "attempt": ctx["attempt"], "now": ctx["now"] }))
}
"#;
    exercise(
        PolyLang::Rust,
        "greet.rs",
        src,
        &[("cargo", "--version")],
        true,
    )
    .await;
}

/// A host that answers `ctx.sql` only once every request it expects is waiting on it.
struct AllAtOnce(tokio::sync::Barrier);

#[async_trait]
impl SqlGateway for AllAtOnce {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.wait().await;
        Ok(vec![SqlResult::default(); statements.len()])
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

/// Whether the Rust worker can be built here; when it cannot, a required `rust` fails.
fn rust_ready() -> bool {
    if !compiled_on() {
        skip("rust", COMPILED_OFF);
        return false;
    }
    if !toolchain_ready(&[("cargo", "--version")]) {
        skip("rust", "its toolchain is not installed (cargo)");
        return false;
    }
    true
}

/// A pool of `lang` workers for one handler (`demo/wait@1`), or `None` when its toolchain is
/// missing or compiled workers are not built here (set `BLOK_POLYGLOT_E2E=1`).
async fn lang_pool(
    lang: PolyLang,
    file: &str,
    probes: &[(&str, &str)],
    label: &str,
    src: &str,
    pool_size: usize,
) -> Option<(
    Arc<PersistentLocalWorker>,
    std::path::PathBuf,
    std::path::PathBuf,
)> {
    let slug = lang.slug();
    if lang != PolyLang::Elixir && !compiled_on() {
        skip(slug, COMPILED_OFF);
        return None;
    }
    if !toolchain_ready(probes) {
        let tools: Vec<&str> = probes.iter().map(|(name, _)| *name).collect();
        skip(
            slug,
            &format!("its toolchain is not installed ({})", tools.join(", ")),
        );
        return None;
    }
    let dir = std::env::temp_dir().join(format!("blok-poly-{slug}-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/wait");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join("wait.contract.json"), "{}").unwrap();
    std::fs::write(node_dir.join(file), src).unwrap();
    let (found, path) = discover_poly_handler(&node_dir.join("wait.contract.json")).unwrap();
    assert_eq!(found, lang);
    let handlers = [PolyHandler {
        lang,
        node_id: "demo/wait@1".to_owned(),
        path: path.clone(),
        types: None,
    }];
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let Some(Ok(launch)) = workers.get(&lang) else {
        panic!("{slug} worker failed to prepare: {:?}", workers.get(&lang));
    };
    let pool = PersistentLocalWorker::with_pool_size(Arc::clone(launch), pool_size);
    Some((Arc::new(pool), path, dir))
}

async fn rust_pool(
    label: &str,
    src: &str,
    pool_size: usize,
) -> Option<(
    Arc<PersistentLocalWorker>,
    std::path::PathBuf,
    std::path::PathBuf,
)> {
    let probes = [("cargo", "--version")];
    lang_pool(PolyLang::Rust, "wait.rs", &probes, label, src, pool_size).await
}

/// Runs `n` requests at once and returns the pid each ran on, in the order they finished.
async fn pids_of(
    pool: &Arc<PersistentLocalWorker>,
    path: &std::path::Path,
    n: usize,
    host: Option<Arc<dyn SqlGateway>>,
) -> Vec<u64> {
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..n {
        let (pool, path, host) = (Arc::clone(pool), path.to_owned(), host.clone());
        calls.spawn(async move {
            let mut ctx = NodeContext::new(contract("demo/wait@1"), Arc::new(NoopLogger));
            ctx.sql = host;
            let out = pool.execute("demo/wait@1", &path, &json!({}), &ctx).await;
            out.unwrap()["pid"].as_u64().unwrap()
        });
    }
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let mut pids = Vec::new();
        while let Some(pid) = calls.join_next().await {
            pids.push(pid.unwrap());
        }
        pids
    })
    .await
    .expect("the requests never finished: the worker serves them one at a time")
}

/// Eight requests wait on the host's `ctx.sql` together, on one worker process (ADR 0025): a host
/// that answers only once all eight are waiting proves the worker took them at once.
async fn serves_eight_at_once(lang: PolyLang, file: &str, probes: &[(&str, &str)], src: &str) {
    let Some((pool, path, dir)) = lang_pool(lang, file, probes, "many", src, 1).await else {
        return;
    };
    let host: Arc<dyn SqlGateway> = Arc::new(AllAtOnce(tokio::sync::Barrier::new(8)));
    let pids: std::collections::BTreeSet<u64> = pids_of(&pool, &path, 8, Some(host))
        .await
        .into_iter()
        .collect();
    assert_eq!(
        pids.len(),
        1,
        "eight requests on one {} worker",
        lang.slug()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"use serde_json::{json, Value};

pub fn execute(_input: Value, _ctx: Value) -> Result<Value, NodeError> {
    sql("SELECT 1", Value::Null)?;
    Ok(json!({ "pid": std::process::id() }))
}
"#;
    serves_eight_at_once(PolyLang::Rust, "wait.rs", &[("cargo", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn go_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"package wait

import (
	"os"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	if _, err := blok.Sql(ctx, "SELECT 1"); err != nil {
		return nil, err
	}
	return map[string]any{"pid": os.Getpid()}, nil
}
"#;
    serves_eight_at_once(PolyLang::Go, "wait.go", &[("go", "version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn java_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"import blok.Blok;
import java.util.Map;

public final class Wait {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        Blok.sql(ctx, "SELECT 1");
        return Map.of("pid", ProcessHandle.current().pid());
    }
}
"#;
    let probes = [("java", "-version"), ("javac", "-version")];
    serves_eight_at_once(PolyLang::Java, "wait.java", &probes, src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kotlin_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"import blok.Blok

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    Blok.sql(ctx, "SELECT 1")
    return mapOf("pid" to ProcessHandle.current().pid())
}
"#;
    let probes = [
        ("kotlinc", "-version"),
        ("java", "-version"),
        ("javac", "-version"),
    ];
    serves_eight_at_once(PolyLang::Kotlin, "wait.kt", &probes, src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csharp_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"using System.Text.Json.Nodes;

public static class Wait
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        Blok.Sql("SELECT 1");
        return new Dictionary<string, object?> { ["pid"] = Environment.ProcessId };
    }
}
"#;
    serves_eight_at_once(PolyLang::CSharp, "wait.cs", &[("dotnet", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elixir_worker_serves_eight_requests_waiting_on_the_host_at_once() {
    let src = r#"
defmodule Wait do
  def execute(_input, ctx) do
    Blok.sql(ctx, "SELECT 1")
    %{"pid" => String.to_integer(System.pid())}
  end
end
"#;
    serves_eight_at_once(PolyLang::Elixir, "wait.ex", &[("elixir", "--version")], src).await;
}

/// A Rust handler that blocks its thread (a synchronous HTTP call, a sleep) holds its worker, so
/// the host sends the next request to another worker instead of queueing it behind (ADR 0025).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocking_rust_handler_does_not_hold_back_the_next_request() {
    let src = r#"use serde_json::{json, Value};

pub fn execute(_input: Value, _ctx: Value) -> Result<Value, NodeError> {
    std::thread::sleep(std::time::Duration::from_millis(800));
    Ok(json!({ "pid": std::process::id() }))
}
"#;
    let Some((pool, path, dir)) = rust_pool("blocking", src, 2).await else {
        return;
    };
    pool.prewarm().await.unwrap();
    let started = Instant::now();
    let pids = pids_of(&pool, &path, 2, None).await;
    let took = started.elapsed();
    assert_ne!(pids[0], pids[1], "the second request ran on another worker");
    assert!(
        took.as_millis() < 1500,
        "the two ran side by side, not in turn: {took:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Rust handler may read and return its own types (ADR 0024): it shares the worker with a
/// `Value` handler, `sql_rows` decodes rows straight into a struct, and the contract still binds
/// what it returns.
#[tokio::test]
async fn rust_typed_handlers_share_a_worker_with_value_handlers() {
    if !rust_ready() {
        return;
    }
    let typed = r#"#[derive(Deserialize)]
struct Ask {
    name: String,
}

#[derive(Deserialize)]
struct Row {
    greeting: String,
}

#[derive(Serialize)]
struct Answer {
    greeting: String,
    node: Value,
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<bool>,
}

pub fn execute(input: Ask, ctx: Value) -> Result<Answer, NodeError> {
    if input.name == "misfit" {
        sql_rows::<Row>("SELECT 1 AS other", Value::Null)?;
    }
    let row = sql_rows::<Row>("SELECT 'Hello, ' || $1 || '!' AS greeting", json!([input.name]))?
        .pop()
        .ok_or_else(|| NodeError::new("sql_error", "no row"))?;
    let extra = (input.name == "drift").then_some(true);
    Ok(Answer { greeting: row.greeting, node: ctx["nodeId"].clone(), pid: std::process::id(), extra })
}
"#;
    let plain = r#"pub fn execute(input: Value, ctx: Value) -> Result<Value, NodeError> {
    let name = input["name"].as_str().unwrap_or_default();
    Ok(json!({ "greeting": format!("Hi, {name}!"), "node": ctx["nodeId"], "pid": std::process::id() }))
}
"#;
    let dir = std::env::temp_dir().join(format!("blok-poly-rust-typed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut handlers = Vec::new();
    for (name, id, source) in [
        ("typed", "demo/typed@1", typed),
        ("plain", "demo/plain@1", plain),
    ] {
        let node_dir = dir.join("nodes/v1").join(name);
        let contract_file = node_dir.join(format!("{name}.contract.json"));
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(&contract_file, "{}").unwrap();
        std::fs::write(node_dir.join(format!("{name}.rs")), source).unwrap();
        let (lang, path) = discover_poly_handler(&contract_file).unwrap();
        assert_eq!(lang, PolyLang::Rust);
        handlers.push(PolyHandler {
            lang,
            node_id: id.to_owned(),
            path,
            types: None,
        });
    }
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let Some(Ok(launch)) = workers.get(&PolyLang::Rust) else {
        panic!(
            "rust worker failed to prepare: {:?}",
            workers.get(&PolyLang::Rust)
        );
    };
    let pool = Arc::new(LocalWorkerPool::new());
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let mut builder = EngineBuilder::new().sql(store as Arc<dyn SqlGateway>);
    for handler in &handlers {
        builder = builder.node(Arc::new(LocalScriptNodeHandler::new(
            contract(&handler.node_id),
            Arc::clone(launch),
            handler.path.clone(),
            Arc::clone(&pool),
        )));
    }
    let (engine, _) = builder.build().unwrap();

    let ask = |name: &str| json!({ "name": name });
    let first = engine.call("demo/typed@1", ask("Ada")).await.unwrap();
    assert_eq!(first["greeting"], "Hello, Ada!");
    assert_eq!(first["node"], "demo/typed@1");
    let plain = engine.call("demo/plain@1", ask("Ada")).await.unwrap();
    assert_eq!(plain["greeting"], "Hi, Ada!");
    assert_eq!(
        plain["pid"], first["pid"],
        "one worker serves both handlers"
    );

    let misfit = engine
        .call("demo/typed@1", ask("misfit"))
        .await
        .unwrap_err();
    assert_eq!(misfit.code, "sql_error");
    assert!(
        misfit.message.contains("does not fit"),
        "{}",
        misfit.message
    );
    let drift = engine.call("demo/typed@1", ask("drift")).await.unwrap_err();
    assert_eq!(
        drift.code, "invalid_output",
        "the closed contract binds a typed output"
    );

    let after = engine.call("demo/typed@1", ask("Grace")).await.unwrap();
    assert_eq!(after["greeting"], "Hello, Grace!");
    assert_eq!(
        after["pid"], first["pid"],
        "the worker survives both errors"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn swift_handler_runs_on_persistent_worker() {
    let src = r#"import Foundation

struct NodeError: Error {
    let code: String
    let message: String
}

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    print("swift debug log must go to stderr")
    let name = input["name"] as? String ?? ""
    if name == "bad" { throw NodeError(code: "forbidden_name", message: "forbidden name") }
    let sql = ctx["sql"] as! (Any, [Any]) throws -> Any
    if name == "sql" { _ = try sql([["sql": "SELECT 1"], ["sql": "SELECT nope FROM missing_table"]], []) }
    if name == "expect" { _ = try sql([["sql": "SELECT 1", "expect": ["rows": 2]]], []) }
    let res = try sql("SELECT 'Hello, ' || $1 || '!' AS greeting", [name]) as! [String: Any]
    let greeting = (res["rows"] as! [[String: Any]])[0]["greeting"] as! String
    return ["greeting": greeting, "node": ctx["nodeId"] as? String ?? "", "pid": Int(ProcessInfo.processInfo.processIdentifier), "stepKey": ctx["stepKey"] as? String ?? "", "attempt": ctx["attempt"] as? Int ?? 0, "now": ctx["now"] as? Int ?? 0]
}
"#;
    exercise(
        PolyLang::Swift,
        "greet.swift",
        src,
        &[("swift", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn java_handler_runs_on_persistent_worker() {
    let src = r#"import java.util.List;
import java.util.Map;
import java.util.function.BiFunction;

public final class Greet {
    static final class NodeError extends RuntimeException {
        private final String code;

        NodeError(String code, String message) {
            super(message);
            this.code = code;
        }

        public String getCode() {
            return code;
        }
    }

    @SuppressWarnings("unchecked")
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        System.out.println("java debug log must go to stderr");
        String name = String.valueOf(input.get("name"));
        if (name.equals("bad")) throw new NodeError("forbidden_name", "forbidden name");
        BiFunction<Object, Object, Object> sql = (BiFunction<Object, Object, Object>) ctx.get("sql");
        if (name.equals("sql")) sql.apply(List.of(Map.of("sql", "SELECT 1"), Map.of("sql", "SELECT nope FROM missing_table")), null);
        if (name.equals("expect")) sql.apply(List.of(Map.of("sql", "SELECT 1", "expect", Map.of("rows", 2))), null);
        Map<String, Object> res = (Map<String, Object>) sql.apply("SELECT 'Hello, ' || $1 || '!' AS greeting", List.of(name));
        Object greeting = ((List<Map<String, Object>>) res.get("rows")).get(0).get("greeting");
        return Map.of("greeting", greeting, "node", ctx.get("nodeId"), "pid", ProcessHandle.current().pid(), "stepKey", ctx.get("stepKey"), "attempt", ctx.get("attempt"), "now", ctx.get("now"));
    }
}
"#;
    let probes = [("java", "-version"), ("javac", "-version")];
    exercise(PolyLang::Java, "greet.java", src, &probes, true).await;
}

#[tokio::test]
async fn kotlin_handler_runs_on_persistent_worker() {
    let src = r#"class NodeError(val code: String, message: String) : Exception(message)

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    println("kotlin debug log must go to stderr")
    val name = input["name"] as? String ?: ""
    if (name == "bad") throw NodeError("forbidden_name", "forbidden name")
    @Suppress("UNCHECKED_CAST")
    val sql = ctx["sql"] as java.util.function.BiFunction<Any?, Any?, Any?>
    if (name == "sql") sql.apply(listOf(mapOf("sql" to "SELECT 1"), mapOf("sql" to "SELECT nope FROM missing_table")), null)
    if (name == "expect") sql.apply(listOf(mapOf("sql" to "SELECT 1", "expect" to mapOf("rows" to 2))), null)
    @Suppress("UNCHECKED_CAST")
    val res = sql.apply("SELECT 'Hello, ' || \$1 || '!' AS greeting", listOf(name)) as Map<String, Any?>
    @Suppress("UNCHECKED_CAST")
    val greeting = (res["rows"] as List<Map<String, Any?>>)[0]["greeting"]
    return mapOf("greeting" to greeting, "node" to ctx["nodeId"], "pid" to ProcessHandle.current().pid(), "stepKey" to ctx["stepKey"], "attempt" to ctx["attempt"], "now" to ctx["now"])
}
"#;
    let probes = [
        ("kotlinc", "-version"),
        ("java", "-version"),
        ("javac", "-version"),
    ];
    exercise(PolyLang::Kotlin, "greet.kt", src, &probes, true).await;
}

#[tokio::test]
async fn csharp_handler_runs_on_persistent_worker() {
    let src = r#"using System.Text.Json.Nodes;

public sealed class NodeError : Exception
{
    public string Code { get; }

    public NodeError(string code, string message) : base(message) => Code = code;
}

public static class Greet
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        Console.WriteLine("csharp debug log must go to stderr");
        var name = input["name"]?.GetValue<string>() ?? "";
        if (name == "bad") throw new NodeError("forbidden_name", "forbidden name");
        if (name == "sql") Blok.Sql(new JsonArray(new JsonObject { ["sql"] = "SELECT 1" }, new JsonObject { ["sql"] = "SELECT nope FROM missing_table" }));
        if (name == "expect") Blok.Sql(new JsonArray(new JsonObject { ["sql"] = "SELECT 1", ["expect"] = new JsonObject { ["rows"] = 2 } }));
        var greeting = Blok.Sql("SELECT 'Hello, ' || $1 || '!' AS greeting", name)["rows"]![0]!["greeting"]!.GetValue<string>();
        return new Dictionary<string, object?>
        {
            ["greeting"] = greeting,
            ["node"] = ctx["nodeId"]?.GetValue<string>(),
            ["pid"] = Environment.ProcessId,
            ["stepKey"] = ctx["stepKey"]?.GetValue<string>(),
            ["attempt"] = ctx["attempt"]?.GetValue<int>(),
            ["now"] = ctx["now"]?.GetValue<long>(),
        };
    }
}
"#;
    exercise(
        PolyLang::CSharp,
        "greet.cs",
        src,
        &[("dotnet", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn dart_handler_runs_on_persistent_worker() {
    let src = r#"import 'dart:io';

class NodeError implements Exception {
  final String code;
  final String message;
  // No toString override: the worker must still report `message`.
  NodeError(this.code, this.message);
}

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  print('dart debug log must go to stderr');
  final name = input['name'] as String? ?? '';
  if (name == 'bad') throw NodeError('forbidden_name', 'forbidden name');
  final sql = ctx['sql'];
  if (name == 'sql') await sql([{'sql': 'SELECT 1'}, {'sql': 'SELECT nope FROM missing_table'}]);
  if (name == 'expect') await sql([{'sql': 'SELECT 1', 'expect': {'rows': 2}}]);
  final res = await sql("SELECT 'Hello, ' || \$1 || '!' AS greeting", [name]) as Map;
  return {'greeting': res['rows'][0]['greeting'], 'node': ctx['nodeId'], 'pid': pid, 'stepKey': ctx['stepKey'], 'attempt': ctx['attempt'], 'now': ctx['now']};
}
"#;
    exercise(
        PolyLang::Dart,
        "greet.dart",
        src,
        &[("dart", "--version")],
        true,
    )
    .await;
}

// The `blok` API of each worker (BLOK-92): `Sql`, a shared `BlokError` and a typed `Ctx`, with no
// cast of `ctx["sql"]`. The handlers above keep the older map-and-cast style, which still works.

#[tokio::test]
async fn go_handler_uses_the_blok_api() {
    let src = r#"package greet

import "blokworker/blok"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	name, _ := input["name"].(string)
	switch name {
	case "bad":
		return nil, blok.NewError("forbidden_name", "forbidden name")
	case "wait":
		return nil, blok.WithDetails(blok.NewRetryError("rate_limited", "busy", 7000), map[string]any{"status": 429})
	case "sql":
		_, err := blok.SqlBatch(ctx, []blok.Statement{{Sql: "SELECT 1"}, {Sql: "SELECT nope FROM missing_table"}})
		return nil, err
	case "expect":
		_, err := blok.SqlBatch(ctx, []blok.Statement{{Sql: "SELECT 1", Expect: map[string]any{"rows": 2}}})
		return nil, err
	}
	res, err := blok.Sql(ctx, `SELECT 'Hello, ' || $1 || '!' AS greeting, 7 AS pid`, name)
	if err != nil {
		return nil, err
	}
	c := blok.CtxOf(ctx)
	return map[string]any{"greeting": res.Rows[0]["greeting"], "node": c.NodeID, "pid": res.Rows[0]["pid"], "stepKey": c.StepKey, "attempt": c.Attempt, "now": c.Now}, nil
}
"#;
    exercise_api(PolyLang::Go, "greet.go", src, &[("go", "version")], true).await;
}

#[tokio::test]
async fn rust_handler_uses_the_blok_api() {
    let src = r#"pub fn execute(input: Value, ctx: Ctx) -> Result<Value, BlokError> {
    let name = input["name"].as_str().unwrap_or_default();
    if name == "bad" {
        return Err(BlokError::new("forbidden_name", "forbidden name"));
    }
    if name == "wait" {
        return Err(BlokError::new("rate_limited", "busy").retry_after_ms(7000).details(json!({ "status": 429 })));
    }
    if name == "sql" {
        sql(json!([{ "sql": "SELECT 1" }, { "sql": "SELECT nope FROM missing_table" }]), Value::Null)?;
    }
    if name == "expect" {
        sql(json!([{ "sql": "SELECT 1", "expect": { "rows": 2 } }]), Value::Null)?;
    }
    let res = sql("SELECT 'Hello, ' || $1 || '!' AS greeting", json!([name]))?;
    Ok(json!({ "greeting": res["rows"][0]["greeting"], "node": ctx.node_id, "pid": std::process::id(), "stepKey": ctx.step_key, "attempt": ctx.attempt, "now": ctx.now }))
}
"#;
    exercise_api(
        PolyLang::Rust,
        "greet.rs",
        src,
        &[("cargo", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn java_handler_uses_the_blok_api() {
    let src = r#"import blok.Blok;
import blok.BlokError;
import java.util.List;
import java.util.Map;

public final class Greet {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        String name = String.valueOf(input.get("name"));
        if (name.equals("bad")) throw new BlokError("forbidden_name", "forbidden name");
        if (name.equals("wait")) throw new BlokError("rate_limited", "busy", 7000).details(java.util.Map.of("status", 429));
        if (name.equals("sql")) Blok.sqlBatch(ctx, List.of(Blok.statement("SELECT 1"), Blok.statement("SELECT nope FROM missing_table")));
        if (name.equals("expect")) Blok.sqlBatch(ctx, List.of(Map.of("sql", "SELECT 1", "expect", Map.of("rows", 2))));
        Object greeting = Blok.sql(ctx, "SELECT 'Hello, ' || $1 || '!' AS greeting", name).rows().get(0).get("greeting");
        Blok.Ctx c = Blok.ctx(ctx);
        return Map.of("greeting", greeting, "node", c.nodeId(), "pid", ProcessHandle.current().pid(), "stepKey", c.stepKey(), "attempt", c.attempt(), "now", c.now());
    }
}
"#;
    let probes = [("java", "-version"), ("javac", "-version")];
    exercise_api(PolyLang::Java, "greet.java", src, &probes, true).await;
}

#[tokio::test]
async fn kotlin_handler_uses_the_blok_api() {
    let src = r#"import blok.Blok
import blok.BlokError

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    val name = input["name"] as? String ?: ""
    if (name == "bad") throw BlokError("forbidden_name", "forbidden name")
    if (name == "wait") throw BlokError("rate_limited", "busy", 7000).details(mapOf("status" to 429))
    if (name == "sql") Blok.sqlBatch(ctx, listOf(Blok.statement("SELECT 1"), Blok.statement("SELECT nope FROM missing_table")))
    if (name == "expect") Blok.sqlBatch(ctx, listOf(mapOf("sql" to "SELECT 1", "expect" to mapOf("rows" to 2))))
    val greeting = Blok.sql(ctx, "SELECT 'Hello, ' || \$1 || '!' AS greeting", name).rows()[0]["greeting"]
    val c = Blok.ctx(ctx)
    return mapOf("greeting" to greeting, "node" to c.nodeId(), "pid" to ProcessHandle.current().pid(), "stepKey" to c.stepKey(), "attempt" to c.attempt(), "now" to c.now())
}
"#;
    let probes = [
        ("kotlinc", "-version"),
        ("java", "-version"),
        ("javac", "-version"),
    ];
    exercise_api(PolyLang::Kotlin, "greet.kt", src, &probes, true).await;
}

#[tokio::test]
async fn csharp_handler_uses_the_blok_api() {
    let src = r#"using System.Text.Json.Nodes;

public static class Greet
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        var name = input["name"]?.GetValue<string>() ?? "";
        if (name == "bad") throw new BlokError("forbidden_name", "forbidden name");
        if (name == "wait") throw new BlokError("rate_limited", "busy", 7000) { Details = new { status = 429 } };
        if (name == "sql") Blok.Sql(new JsonArray(new JsonObject { ["sql"] = "SELECT 1" }, new JsonObject { ["sql"] = "SELECT nope FROM missing_table" }));
        if (name == "expect") Blok.Sql(new JsonArray(new JsonObject { ["sql"] = "SELECT 1", ["expect"] = new JsonObject { ["rows"] = 2 } }));
        var greeting = Blok.Sql("SELECT 'Hello, ' || $1 || '!' AS greeting", name)["rows"]![0]!["greeting"]!.GetValue<string>();
        var c = BlokCtx.Of(ctx);
        return new Dictionary<string, object?>
        {
            ["greeting"] = greeting,
            ["node"] = c.NodeId,
            ["pid"] = Environment.ProcessId,
            ["stepKey"] = c.StepKey,
            ["attempt"] = c.Attempt,
            ["now"] = c.Now,
        };
    }
}
"#;
    exercise_api(
        PolyLang::CSharp,
        "greet.cs",
        src,
        &[("dotnet", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn swift_handler_uses_the_blok_api() {
    let src = r#"import Blok
import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let name = input["name"] as? String ?? ""
    if name == "bad" { throw BlokError("forbidden_name", "forbidden name") }
    if name == "wait" { throw BlokError("rate_limited", "busy", retryAfterMs: 7000, details: ["status": 429]) }
    if name == "sql" { _ = try sqlBatch(ctx, [["sql": "SELECT 1"], ["sql": "SELECT nope FROM missing_table"]]) }
    if name == "expect" { _ = try sqlBatch(ctx, [["sql": "SELECT 1", "expect": ["rows": 2]]]) }
    let res = try sql(ctx, "SELECT 'Hello, ' || $1 || '!' AS greeting", [name])
    let c = Ctx(ctx)
    return ["greeting": res.rows[0]["greeting"] as? String ?? "", "node": c.nodeId, "pid": Int(ProcessInfo.processInfo.processIdentifier), "stepKey": c.stepKey ?? "", "attempt": c.attempt, "now": c.now]
}
"#;
    exercise_api(
        PolyLang::Swift,
        "greet.swift",
        src,
        &[("swift", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn dart_handler_uses_the_blok_api() {
    let src = r#"import 'dart:io';

import 'package:blok/blok.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final name = input['name'] as String? ?? '';
  if (name == 'bad') throw BlokError('forbidden_name', 'forbidden name');
  if (name == 'wait') throw BlokError('rate_limited', 'busy', retryAfterMs: 7000, details: {'status': 429});
  if (name == 'sql') await sqlBatch(ctx, [{'sql': 'SELECT 1'}, {'sql': 'SELECT nope FROM missing_table'}]);
  if (name == 'expect') await sqlBatch(ctx, [{'sql': 'SELECT 1', 'expect': {'rows': 2}}]);
  final res = await sql(ctx, "SELECT 'Hello, ' || \$1 || '!' AS greeting", [name]);
  final c = Ctx(ctx);
  return {'greeting': res.rows.first['greeting'], 'node': c.nodeId, 'pid': pid, 'stepKey': c.stepKey, 'attempt': c.attempt, 'now': c.now};
}
"#;
    exercise_api(
        PolyLang::Dart,
        "greet.dart",
        src,
        &[("dart", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn elixir_handler_uses_the_blok_api() {
    let src = r#"
defmodule GreetApi do
  def execute(input, ctx) do
    if input["name"] == "bad", do: raise(Blok.Error, code: "forbidden_name", message: "forbidden name")
    if input["name"] == "wait", do: raise(Blok.Error, code: "rate_limited", message: "busy", retry_after_ms: 7000, details: %{status: 429})
    if input["name"] == "sql", do: Blok.sql(ctx, [%{"sql" => "SELECT 1"}, %{"sql" => "SELECT nope FROM missing_table"}])
    if input["name"] == "expect", do: Blok.sql(ctx, [%{"sql" => "SELECT 1", "expect" => %{"rows" => 2}}])
    [row] = Blok.sql(ctx, "SELECT 'Hello, ' || $1 || '!' AS greeting", [input["name"]])["rows"]
    %{"greeting" => row["greeting"], "node" => ctx["nodeId"], "pid" => String.to_integer(System.pid()), "stepKey" => ctx["stepKey"], "attempt" => ctx["attempt"], "now" => ctx["now"]}
  end
end
"#;
    exercise_api(
        PolyLang::Elixir,
        "greet.ex",
        src,
        &[("elixir", "--version")],
        false,
    )
    .await;
}
