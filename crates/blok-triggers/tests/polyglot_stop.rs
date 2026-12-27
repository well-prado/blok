//! A handler hears that its run was asked to stop (BLOK-463), in every language. Two requests work
//! at once; the run of one is asked to stop, and that one ends in under a second with what it did,
//! while the other goes on to its end. See `support/poly.rs` for what runs where.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{CallOptions, Engine, EngineBuilder, Logger, NodeLine, StopFlag};
use blok_triggers::{LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PolyLang};
use serde_json::{Value, json};
use tokio::sync::watch;

#[path = "support/poly.rs"]
mod support;

const NODE_ID: &str = "demo/stop@1";

/// How many handlers said they began.
struct Began(watch::Sender<usize>);

impl Logger for Began {
    fn info(&self, _message: &str) {}
    fn error(&self, _message: &str) {}
    fn line(&self, _line: NodeLine) -> Option<NodeLine> {
        self.0.send_modify(|began| *began += 1);
        None
    }
}

fn engine(ready: &support::Ready, began: &Arc<Began>) -> Arc<Engine> {
    let field = |name: &str, kind: &str| {
        let fields = BTreeMap::from([(name.to_owned(), JsonSchema::kind(kind))]);
        JsonSchema::object(fields, vec![name.to_owned()]).closed()
    };
    let contract = NodeContract::new(
        NODE_ID,
        field("forMs", "integer"),
        field("stopped", "boolean"),
    );
    let node = LocalScriptNodeHandler::new(
        contract,
        Arc::clone(&ready.launch),
        ready.path.clone(),
        Arc::new(LocalWorkerPool::new()),
    );
    let (engine, _) = EngineBuilder::new()
        .logger(Arc::clone(began) as Arc<dyn Logger>)
        .node(Arc::new(node))
        .build()
        .unwrap();
    Arc::new(engine)
}

/// One request that works for `for_ms`, and when it answered.
async fn call(engine: Arc<Engine>, for_ms: u64, stop: StopFlag) -> (Value, Instant) {
    let options = CallOptions {
        run_id: Some(format!("run-{for_ms}")),
        key: Some("work".to_owned()),
        cancel_seen: Some(stop),
        ..CallOptions::default()
    };
    let call = engine.call_with_options(NODE_ID, json!({ "forMs": for_ms }), options);
    let out = tokio::time::timeout(Duration::from_mins(1), call).await;
    (out.expect("the call never ended").unwrap(), Instant::now())
}

async fn prove(ready: Option<support::Ready>) {
    let Some(ready) = ready else { return };
    let began = Arc::new(Began(watch::Sender::new(0)));
    let engine = engine(&ready, &began);
    let (stop, never) = (StopFlag::new(false), StopFlag::new(false));
    let stopped = tokio::spawn(call(Arc::clone(&engine), 30_000, stop.clone()));
    let other = tokio::spawn(call(Arc::clone(&engine), 1_500, never));
    let mut began = began.0.subscribe();
    began.wait_for(|began| *began == 2).await.unwrap();
    let asked = Instant::now();
    stop.raise();
    let (out, at) = stopped.await.unwrap();
    assert_eq!(out, json!({ "stopped": true }));
    let took = at.duration_since(asked);
    assert!(
        took < Duration::from_secs(1),
        "it stopped only after {took:?}"
    );
    assert_eq!(other.await.unwrap().0, json!({ "stopped": false }));
}

const JS: &str = r#"export default async function execute({ forMs }, ctx) {
  ctx.log.info("began");
  const { signal } = ctx;
  await new Promise((resolve) => {
    setTimeout(resolve, forMs);
    signal.addEventListener("abort", resolve);
  });
  if (signal.aborted && signal.reason.code !== "run_cancelled") throw signal.reason;
  return { stopped: signal.aborted };
}
"#;

#[tokio::test]
async fn node_stops() {
    prove(support::script(LocalWorkerKind::NodeJs, "stop.mjs", JS)).await;
}

#[tokio::test]
async fn bun_stops() {
    prove(support::script(LocalWorkerKind::Bun, "stop.mjs", JS)).await;
}

#[tokio::test]
async fn python_stops() {
    let src = r#"import time

def execute(input, ctx):
    ctx["log"].info("began")
    ends = time.monotonic() + input["forMs"] / 1000
    while time.monotonic() < ends:
        if ctx["stopped"]():
            return {"stopped": True}
        time.sleep(0.02)
    return {"stopped": False}
"#;
    prove(support::script(LocalWorkerKind::Python3, "stop.py", src)).await;
}

async fn poly(lang: PolyLang, file: &str, source: &str) {
    prove(support::poly(lang, NODE_ID, file, source).await).await;
}

#[tokio::test]
async fn ruby_stops() {
    let src = r#"def execute(input, ctx)
  ctx["log"].info("began")
  (input["forMs"] / 20).times do
    return { "stopped" => true } if ctx["stopped"].call
    sleep 0.02
  end
  { "stopped" => false }
end
"#;
    poly(PolyLang::Ruby, "stop.rb", src).await;
}

#[tokio::test]
async fn php_stops() {
    let src = r"<?php
return function (array $input, array $ctx) {
    $ctx['log']->info('began');
    for ($i = 0; $i < $input['forMs'] / 20; $i++) {
        if ($ctx['stopped']()) return ['stopped' => true];
        usleep(20000);
    }
    return ['stopped' => false];
};
";
    poly(PolyLang::Php, "stop.php", src).await;
}

#[tokio::test]
async fn elixir_stops() {
    let src = r#"defmodule Stop do
  def execute(%{"forMs" => for_ms}, ctx) do
    Blok.Log.info(ctx, "began")
    %{"stopped" => work(ctx, div(for_ms, 20))}
  end

  defp work(ctx, 0), do: Blok.stopped?(ctx)

  defp work(ctx, left) do
    Process.sleep(20)
    Blok.stopped?(ctx) or work(ctx, left - 1)
  end
end
"#;
    poly(PolyLang::Elixir, "stop.ex", src).await;
}

#[tokio::test]
async fn go_stops() {
    let src = r#"package stop

import (
	"time"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	blok.Log(ctx).Info("began")
	forMs, _ := input["forMs"].(float64)
	select {
	case <-blok.Context(ctx).Done():
	case <-time.After(time.Duration(forMs) * time.Millisecond):
	}
	return map[string]any{"stopped": blok.Stopped(ctx)}, nil
}
"#;
    poly(PolyLang::Go, "stop.go", src).await;
}

#[tokio::test]
async fn rust_stops() {
    let src = r#"use crate::blok::*;
use std::time::Duration;

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    log().info("began", ());
    for _ in 0..input["forMs"].as_u64().unwrap_or(0) / 20 {
        if stopped() {
            return Ok(json!({ "stopped": true }));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(json!({ "stopped": false }))
}
"#;
    poly(PolyLang::Rust, "stop.rs", src).await;
}

#[tokio::test]
async fn java_stops() {
    let src = r#"import blok.Blok;
import java.util.Map;

public final class Stop {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) throws Exception {
        Blok.log(ctx).info("began");
        long parts = ((Number) input.get("forMs")).longValue() / 20;
        for (long i = 0; i < parts && !Blok.stopped(ctx); i++) Thread.sleep(20);
        return Map.of("stopped", Blok.stopped(ctx));
    }
}
"#;
    poly(PolyLang::Java, "stop.java", src).await;
}

#[tokio::test]
async fn kotlin_stops() {
    let src = r#"import blok.Blok

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    Blok.log(ctx).info("began")
    val parts = (input["forMs"] as Number).toLong() / 20
    for (i in 0 until parts) {
        if (Blok.stopped(ctx)) break
        Thread.sleep(20)
    }
    return mapOf("stopped" to Blok.stopped(ctx))
}
"#;
    poly(PolyLang::Kotlin, "stop.kt", src).await;
}

#[tokio::test]
async fn csharp_stops() {
    let src = r#"using System.Text.Json.Nodes;

public static class Stop
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        Blok.Log.Info("began");
        var stopped = Blok.Stopping.WaitHandle.WaitOne((int)input["forMs"]!.GetValue<long>());
        return new { stopped };
    }
}
"#;
    poly(PolyLang::CSharp, "stop.cs", src).await;
}

#[tokio::test]
async fn swift_stops() {
    let src = r#"import Blok
import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    Log(ctx).info("began")
    let ends = Date().addingTimeInterval((input["forMs"] as? Double ?? 0) / 1000)
    while Date() < ends {
        if stopped(ctx) { return ["stopped": true] }
        Thread.sleep(forTimeInterval: 0.02)
    }
    return ["stopped": false]
}
"#;
    poly(PolyLang::Swift, "stop.swift", src).await;
}

#[tokio::test]
async fn dart_stops() {
    let src = r"import 'package:blok/blok.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  Log(ctx).info('began');
  for (var i = 0; i < (input['forMs'] as int) ~/ 20; i++) {
    if (await stopped(ctx)) return {'stopped': true};
    await Future<void>.delayed(const Duration(milliseconds: 20));
  }
  return {'stopped': false};
}
";
    poly(PolyLang::Dart, "stop.dart", src).await;
}
