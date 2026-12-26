//! `ctx.log` and `ctx.metrics` (ADR 0072) in every handler language: each line reaches the
//! logger with the run, the step, the workflow and the trace of the request that said it, eight
//! requests at once included; a name in `redact` never shows its value; a value no JSON holds never
//! fails the handler; the metrics arrive with their labels. In JavaScript, Python, Ruby, PHP and
//! Dart what a handler prints is a line of its run too.
//!
//! Interpreted languages run whenever their toolchain is installed; compiled ones only with
//! `BLOK_POLYGLOT_E2E=1`. `BLOK_POLYGLOT_REQUIRE=all` fails what would be skipped.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use blok_domain::{JsonSchema, NodeContract, Span};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, LogLevel, Logger, Measure, MeasureKind, NodeLine, SpanSink,
    SqlGateway,
};
use blok_store_sql::SqlStore;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, POLYGLOT_REQUIRE_ENV, PolyHandler,
    PolyLang, WorkerLaunch, discover_poly_handler, polyglot_required, prepare_poly_workers,
};
use serde_json::json;

const NODE_ID: &str = "demo/says@1";
const AT_ONCE: usize = 8;

#[derive(Default)]
struct Heard {
    lines: Mutex<Vec<NodeLine>>,
    measures: Mutex<Vec<Measure>>,
}

impl Logger for Heard {
    fn info(&self, _message: &str) {}
    fn error(&self, _message: &str) {}
    fn line(&self, line: NodeLine) -> Option<NodeLine> {
        self.lines.lock().unwrap().push(line);
        None
    }
}

impl SpanSink for Heard {
    fn record(&self, _span: Span) {}
    fn measure(&self, measure: Measure) -> Option<String> {
        self.measures.lock().unwrap().push(measure);
        None
    }
}

fn contract() -> NodeContract {
    let who = || BTreeMap::from([("who".to_owned(), JsonSchema::kind("string"))]);
    let required = || vec!["who".to_owned()];
    let mut contract = NodeContract::new(
        NODE_ID,
        JsonSchema::object(who(), required()),
        JsonSchema::object(who(), required()).closed(),
    );
    contract.effects.push("db".to_owned());
    contract
}

fn installed(program: &str, arg: &str) -> bool {
    let key = format!("BLOK_{}_BIN", program.to_ascii_uppercase());
    let bin = std::env::var(key).unwrap_or_else(|_| program.to_owned());
    std::process::Command::new(bin)
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success())
}

fn skips(slug: &str, is_compiled: bool, probes: &[(&str, &str)]) -> bool {
    let is_off = is_compiled && std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1");
    if !is_off && probes.iter().all(|(bin, arg)| installed(bin, arg)) {
        return false;
    }
    assert!(
        !polyglot_required(slug),
        "{slug} is required by {POLYGLOT_REQUIRE_ENV}"
    );
    eprintln!("skip {slug}");
    true
}

fn folder(slug: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-says-{slug}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nodes/v1/says")).unwrap();
    dir
}

async fn poly(lang: PolyLang, file: &str, source: &str, probes: &[(&str, &str)], prints: bool) {
    let is_compiled = !matches!(lang, PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir);
    if skips(lang.slug(), is_compiled, probes) {
        return;
    }
    let dir = folder(lang.slug());
    let node = dir.join("nodes/v1/says");
    std::fs::write(node.join("says.contract.json"), "{}").unwrap();
    std::fs::write(node.join(file), source).unwrap();
    let (_, path) = discover_poly_handler(&node.join("says.contract.json")).unwrap();
    let handlers = [PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path: path.clone(),
        types: None,
    }];
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let Some(Ok(launch)) = workers.get(&lang) else {
        panic!(
            "{} worker failed to prepare: {:?}",
            lang.slug(),
            workers.get(&lang)
        );
    };
    prove(Arc::clone(launch), &path, prints).await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn script(slug: &str, launch: WorkerLaunch, file: &str, source: &str) {
    let program = if slug == "nodejs" { "node" } else { slug };
    if skips(slug, false, &[(program, "--version")]) {
        return;
    }
    let dir = folder(slug);
    let path = dir.join("nodes/v1/says").join(file);
    std::fs::write(&path, source).unwrap();
    prove(Arc::new(launch), &path, true).await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn prove(launch: Arc<WorkerLaunch>, path: &Path, prints: bool) {
    let heard = Arc::new(Heard::default());
    let engine = engine(launch, path, &heard).await;
    let mut calls = tokio::task::JoinSet::new();
    for n in 0..AT_ONCE {
        let engine = Arc::clone(&engine);
        calls.spawn(async move { call(&engine, n).await });
    }
    while let Some(done) = calls.join_next().await {
        done.unwrap();
    }
    let lines = heard.lines.lock().unwrap();
    for n in 0..AT_ONCE {
        let mine: Vec<&NodeLine> = lines
            .iter()
            .filter(|line| line.origin.run_id == Some(format!("run-{n}")))
            .collect();
        prove_lines(&mine, n, prints);
    }
    let expected = AT_ONCE * if prints { 4 } else { 3 };
    assert_eq!(lines.len(), expected, "{lines:#?}");
    prove_measures(&heard.measures.lock().unwrap());
}

async fn engine(launch: Arc<WorkerLaunch>, path: &Path, heard: &Arc<Heard>) -> Arc<Engine> {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let node = LocalScriptNodeHandler::new(
        contract(),
        launch,
        path.to_owned(),
        Arc::new(LocalWorkerPool::new()),
    );
    let (engine, _) = EngineBuilder::new()
        .sql(store as Arc<dyn SqlGateway>)
        .logger(Arc::clone(heard) as Arc<dyn Logger>)
        .span_sink(Arc::clone(heard) as Arc<dyn SpanSink>)
        .redact_keys(["cpf"])
        .node(Arc::new(node))
        .build()
        .unwrap();
    Arc::new(engine)
}

async fn call(engine: &Engine, n: usize) {
    let options = CallOptions {
        run_id: Some(format!("run-{n}")),
        key: Some("says".to_owned()),
        ..CallOptions::default()
    };
    let who = format!("who-{n}");
    let call = engine.call_with_options(NODE_ID, json!({ "who": who }), options);
    let out = tokio::time::timeout(Duration::from_mins(1), call).await;
    assert_eq!(
        out.expect("the call never ended").unwrap(),
        json!({ "who": who })
    );
}

/// The lines of one request, in the order it said them, each with that request's own name.
fn prove_lines(mine: &[&NodeLine], n: usize, prints: bool) {
    let mut expected = vec![
        (LogLevel::Info, format!("hello who-{n}"), false),
        (LogLevel::Warn, format!("after who-{n}"), false),
        (LogLevel::Error, format!("odd who-{n}"), false),
    ];
    if prints {
        expected.push((LogLevel::Info, format!("printed who-{n}"), true));
    }
    let said: Vec<_> = mine
        .iter()
        .map(|line| (line.level, line.message.clone(), line.printed))
        .collect();
    assert_eq!(said, expected);
    for line in mine {
        assert_eq!(line.origin.step.as_deref(), Some("says"));
        assert_eq!(line.origin.node_id, NODE_ID);
        assert_eq!(line.origin.attempt, 1);
    }
    let hello = &mine[0].fields;
    assert_eq!(hello["cents"], json!(990));
    assert_eq!(hello["cpf"], json!("[REDACTED]"), "{hello:?}");
}

fn prove_measures(measures: &[Measure]) {
    for (kind, name, value) in [
        (MeasureKind::Count, "greetings", 2.0),
        (MeasureKind::Gauge, "seats", -3.0),
        (MeasureKind::Time, "quote_ms", 12.5),
    ] {
        let given: Vec<&Measure> = measures.iter().filter(|m| m.name == name).collect();
        assert_eq!(given.len(), AT_ONCE, "{name}");
        for measure in given {
            assert_eq!(measure.kind, kind, "{name}");
            assert!(
                (measure.value - value).abs() < 1e-9,
                "{name}: {}",
                measure.value
            );
            let plan = ("plan".to_owned(), "pro".to_owned());
            assert_eq!(measure.labels, [plan], "{name}");
        }
    }
}

const JS: &str = r#"export default async function execute({ who }, ctx) {
  ctx.log.info(`hello ${who}`, { cents: 990, cpf: "123.456.789-09" });
  ctx.metrics.count("greetings", 2, { plan: "pro" });
  ctx.metrics.gauge("seats", -3, { plan: "pro" });
  ctx.metrics.time("quote_ms", 12.5, { plan: "pro" });
  await ctx.sql("SELECT 1");
  ctx.log.warn(`after ${who}`);
  const loop = { big: 1n };
  loop.loop = loop;
  ctx.log.error(`odd ${who}`, loop);
  await new Promise((resolve) => setTimeout(resolve, 5));
  console.log("printed", who);
  return { who };
}
"#;

#[tokio::test]
async fn node_says() {
    script("nodejs", LocalWorkerKind::NodeJs.launch(), "says.mjs", JS).await;
}

#[tokio::test]
async fn bun_says() {
    script("bun", LocalWorkerKind::Bun.launch(), "says.mjs", JS).await;
}

#[tokio::test]
async fn python_says() {
    let src = r#"
def execute(input, ctx):
    who = input["who"]
    ctx["log"].info(f"hello {who}", {"cents": 990, "cpf": "123.456.789-09"})
    ctx["metrics"].count("greetings", 2, {"plan": "pro"})
    ctx["metrics"].gauge("seats", -3, {"plan": "pro"})
    ctx["metrics"].time("quote_ms", 12.5, {"plan": "pro"})
    ctx["sql"]("SELECT 1")
    ctx["log"].warn(f"after {who}")
    ctx["log"].error(f"odd {who}", nan=float("nan"), it=object())
    print("printed", who)
    return {"who": who}
"#;
    script("python3", LocalWorkerKind::Python3.launch(), "says.py", src).await;
}

#[tokio::test]
async fn ruby_says() {
    let src = r#"def execute(input, ctx)
  who = input["who"]
  ctx["log"].info("hello #{who}", cents: 990, cpf: "123.456.789-09")
  ctx["metrics"].count("greetings", 2, plan: "pro")
  ctx["metrics"].gauge("seats", -3, plan: "pro")
  ctx["metrics"].time("quote_ms", 12.5, plan: "pro")
  ctx["sql"].call("SELECT 1")
  ctx["log"].warn("after #{who}")
  ctx["log"].error("odd #{who}", nan: Float::NAN)
  puts "printed #{who}"
  { "who" => who }
end
"#;
    poly(
        PolyLang::Ruby,
        "says.rb",
        src,
        &[("ruby", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn php_says() {
    let src = r#"<?php
return function (array $input, array $ctx) {
    $who = $input['who'];
    $ctx['log']->info("hello $who", ['cents' => 990, 'cpf' => '123.456.789-09']);
    $ctx['metrics']->count('greetings', 2, ['plan' => 'pro']);
    $ctx['metrics']->gauge('seats', -3, ['plan' => 'pro']);
    $ctx['metrics']->time('quote_ms', 12.5, ['plan' => 'pro']);
    $ctx['sql']('SELECT 1');
    $ctx['log']->warn("after $who");
    $ctx['log']->error("odd $who", ['nan' => NAN, 'bytes' => "\xff"]);
    echo "printed ", $who, "\n";
    return ['who' => $who];
};
"#;
    poly(
        PolyLang::Php,
        "says.php",
        src,
        &[("php", "--version")],
        true,
    )
    .await;
}

#[tokio::test]
async fn elixir_says() {
    let src = r#"defmodule Says do
  def execute(%{"who" => who}, ctx) do
    Blok.Log.info(ctx, "hello #{who}", %{cents: 990, cpf: "123.456.789-09"})
    Blok.Metrics.count(ctx, "greetings", 2, %{plan: "pro"})
    Blok.Metrics.gauge(ctx, "seats", -3, plan: "pro")
    Blok.Metrics.time(ctx, "quote_ms", 12.5, %{plan: "pro"})
    Blok.sql(ctx, "SELECT 1")
    Blok.Log.warn(ctx, "after #{who}")
    Blok.Log.error(ctx, "odd #{who}", %{pid: self()})
    %{"who" => who}
  end
end
"#;
    poly(
        PolyLang::Elixir,
        "says.ex",
        src,
        &[("elixir", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn go_says() {
    let src = r#"package says

import (
	"math"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	who, _ := input["who"].(string)
	plan := blok.Fields{"plan": "pro"}
	blok.Log(ctx).Info("hello "+who, blok.Fields{"cents": 990, "cpf": "123.456.789-09"})
	blok.Metrics(ctx).Count("greetings", 2, plan)
	blok.Metrics(ctx).Gauge("seats", -3, plan)
	blok.Metrics(ctx).Time("quote_ms", 12.5, plan)
	if _, err := blok.Sql(ctx, "SELECT 1"); err != nil {
		return nil, err
	}
	blok.Log(ctx).Warn("after " + who)
	blok.Log(ctx).Error("odd "+who, blok.Fields{"nan": math.NaN()})
	return map[string]any{"who": who}, nil
}
"#;
    poly(PolyLang::Go, "says.go", src, &[("go", "version")], false).await;
}

#[tokio::test]
async fn rust_says() {
    let src = r#"use crate::blok::*;

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    let who = input["who"].as_str().unwrap_or_default();
    log().info(format!("hello {who}"), json!({ "cents": 990, "cpf": "123.456.789-09" }));
    metrics().count("greetings", 2, json!({ "plan": "pro" }));
    metrics().gauge("seats", -3, json!({ "plan": "pro" }));
    metrics().time("quote_ms", 12.5, json!({ "plan": "pro" }));
    sql("SELECT 1", Value::Null)?;
    log().warn(format!("after {who}"), ());
    log().error(format!("odd {who}"), json!({ "nan": f64::NAN }));
    Ok(json!({ "who": who }))
}
"#;
    poly(
        PolyLang::Rust,
        "says.rs",
        src,
        &[("cargo", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn java_says() {
    let src = r#"import blok.Blok;
import java.util.Map;

public final class Says {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        String who = String.valueOf(input.get("who"));
        Map<String, Object> plan = Map.of("plan", "pro");
        Blok.log(ctx).info("hello " + who, Map.of("cents", 990, "cpf", "123.456.789-09"));
        Blok.metrics(ctx).count("greetings", 2, plan);
        Blok.metrics(ctx).gauge("seats", -3, plan);
        Blok.metrics(ctx).time("quote_ms", 12.5, plan);
        Blok.sql(ctx, "SELECT 1");
        Blok.log(ctx).warn("after " + who);
        Blok.log(ctx).error("odd " + who, Map.of("nan", Double.NaN, "it", new Object()));
        return Map.of("who", who);
    }
}
"#;
    let probes = [("java", "-version"), ("javac", "-version")];
    poly(PolyLang::Java, "says.java", src, &probes, false).await;
}

#[tokio::test]
async fn kotlin_says() {
    let src = r#"import blok.Blok

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    val who = input["who"] as String
    val plan = mapOf("plan" to "pro")
    Blok.log(ctx).info("hello $who", mapOf("cents" to 990, "cpf" to "123.456.789-09"))
    Blok.metrics(ctx).count("greetings", 2.0, plan)
    Blok.metrics(ctx).gauge("seats", -3.0, plan)
    Blok.metrics(ctx).time("quote_ms", 12.5, plan)
    Blok.sql(ctx, "SELECT 1")
    Blok.log(ctx).warn("after $who")
    Blok.log(ctx).error("odd $who", mapOf("nan" to Double.NaN))
    return mapOf("who" to who)
}
"#;
    let probes = [
        ("kotlinc", "-version"),
        ("java", "-version"),
        ("javac", "-version"),
    ];
    poly(PolyLang::Kotlin, "says.kt", src, &probes, false).await;
}

#[tokio::test]
async fn csharp_says() {
    let src = r#"using System.Text.Json.Nodes;

public static class Says
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        var who = input["who"]!.GetValue<string>();
        Blok.Log.Info("hello " + who, new { cents = 990, cpf = "123.456.789-09" });
        Blok.Metrics.Count("greetings", 2, new { plan = "pro" });
        Blok.Metrics.Gauge("seats", -3, new { plan = "pro" });
        Blok.Metrics.Time("quote_ms", 12.5, new { plan = "pro" });
        Blok.Sql("SELECT 1");
        Blok.Log.Warn("after " + who);
        Blok.Log.Error("odd " + who, new { nan = double.NaN });
        return new { who };
    }
}
"#;
    poly(
        PolyLang::CSharp,
        "says.cs",
        src,
        &[("dotnet", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn swift_says() {
    let src = r#"import Blok
import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let who = input["who"] as? String ?? ""
    Log(ctx).info("hello \(who)", ["cents": 990, "cpf": "123.456.789-09"])
    Metrics(ctx).count("greetings", 2, ["plan": "pro"])
    Metrics(ctx).gauge("seats", -3, ["plan": "pro"])
    Metrics(ctx).time("quote_ms", 12.5, ["plan": "pro"])
    _ = try sql(ctx, "SELECT 1")
    Log(ctx).warn("after \(who)")
    Log(ctx).error("odd \(who)", ["nan": Double.nan, "at": Date()])
    return ["who": who]
}
"#;
    poly(
        PolyLang::Swift,
        "says.swift",
        src,
        &[("swift", "--version")],
        false,
    )
    .await;
}

#[tokio::test]
async fn dart_says() {
    let src = r"import 'package:blok/blok.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final who = input['who'];
  Log(ctx).info('hello $who', {'cents': 990, 'cpf': '123.456.789-09'});
  Metrics(ctx).count('greetings', 2, {'plan': 'pro'});
  Metrics(ctx).gauge('seats', -3, {'plan': 'pro'});
  Metrics(ctx).time('quote_ms', 12.5, {'plan': 'pro'});
  await sql(ctx, 'SELECT 1');
  Log(ctx).warn('after $who');
  Log(ctx).error('odd $who', {'nan': double.nan, 'it': Object()});
  print('printed $who');
  return {'who': who};
}
";
    poly(
        PolyLang::Dart,
        "says.dart",
        src,
        &[("dart", "--version")],
        true,
    )
    .await;
}
