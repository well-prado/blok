//! The host's key-value store from a handler of every language (ADR 0050, BLOK-681): each call over
//! the worker protocol, on a real store, and the codes a handler catches. See `support/poly.rs` for
//! what runs where.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{EngineBuilder, KvDeliver, KvStore};
use blok_store_sql::{SqlKv, SqlStore};
use blok_triggers::{LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PolyLang};
use serde_json::{Value, json};

#[path = "support/poly.rs"]
mod support;

const NODE_ID: &str = "demo/keep@1";

/// Three subscribers on every channel.
struct Three;

impl KvDeliver for Three {
    fn deliver(&self, _channel: &str, payload: Value) -> usize {
        assert_eq!(payload, json!({ "hi": "olá" }));
        3
    }
}

/// Runs the handler once: it stores, reads, deletes, counts, publishes and catches two refusals.
async fn prove(ready: Option<support::Ready>) {
    let Some(ready) = ready else { return };
    let any = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new(NODE_ID, any(), any());
    contract.effects = vec!["kv".to_owned()];
    let node = LocalScriptNodeHandler::new(
        contract,
        Arc::clone(&ready.launch),
        ready.path.clone(),
        Arc::new(LocalWorkerPool::new()),
    );
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let kv: Arc<dyn KvStore> = Arc::new(SqlKv::new(store, Some(Arc::new(Three)), 100));
    let (engine, _) = EngineBuilder::new()
        .kv(Arc::clone(&kv))
        .node(Arc::new(node))
        .build()
        .unwrap();
    let out = engine.call(NODE_ID, json!({})).await.unwrap();
    let expected = json!({
        "a": { "n": 1, "text": "olá" },
        "gone": null,
        "one": 1,
        "six": 6,
        "heard": 3,
        "text": "kv_not_a_number",
        "ttl": "kv_invalid",
    });
    assert_eq!(out, expected);
}

const JS: &str = r#"export default async function execute(input, { kv }) {
  const code = async (call) => { try { await call(); } catch (err) { return err.code; } };
  await kv.set("a", { n: 1, text: "olá" }, { ttlMs: 60000 });
  const a = await kv.get("a");
  await kv.del("a");
  await kv.set("s", "text");
  return {
    a,
    gone: await kv.get("a", { fresh: true }),
    one: await kv.incr("hits"),
    six: await kv.incr("hits", 5, { ttlMs: 60000 }),
    heard: await kv.publish("room", { hi: "olá" }),
    text: await code(() => kv.incr("s")),
    ttl: await code(() => kv.set("b", 1, { ttlMs: -1.5 })),
  };
}
"#;

#[tokio::test]
async fn node_keeps() {
    prove(support::script(LocalWorkerKind::NodeJs, "keep.mjs", JS)).await;
}

#[tokio::test]
async fn bun_keeps() {
    prove(support::script(LocalWorkerKind::Bun, "keep.mjs", JS)).await;
}

#[tokio::test]
async fn python_keeps() {
    let src = r#"def code(call):
    try:
        call()
    except Exception as err:
        return err.code

def execute(input, ctx):
    kv = ctx["kv"]
    kv.set("a", {"n": 1, "text": "olá"}, ttl_ms=60000)
    a = kv.get("a")
    kv.delete("a")
    kv.set("s", "text")
    return {
        "a": a,
        "gone": kv.get("a", fresh=True),
        "one": kv.incr("hits"),
        "six": kv.incr("hits", 5, ttl_ms=60000),
        "heard": kv.publish("room", {"hi": "olá"}),
        "text": code(lambda: kv.incr("s")),
        "ttl": code(lambda: kv.set("b", 1, ttl_ms=-1.5)),
    }
"#;
    prove(support::script(LocalWorkerKind::Python3, "keep.py", src)).await;
}

async fn poly(lang: PolyLang, file: &str, source: &str) {
    prove(support::poly(lang, NODE_ID, file, source).await).await;
}

#[tokio::test]
async fn ruby_keeps() {
    let src = r#"def code
  yield
  nil
rescue BlokError => e
  e.code
end

def execute(input, ctx)
  kv = ctx["kv"]
  kv.set("a", { "n" => 1, "text" => "olá" }, ttl_ms: 60_000)
  a = kv.get("a")
  kv.delete("a")
  kv.set("s", "text")
  {
    "a" => a,
    "gone" => kv.get("a", fresh: true),
    "one" => kv.incr("hits"),
    "six" => kv.incr("hits", 5, ttl_ms: 60_000),
    "heard" => kv.publish("room", { "hi" => "olá" }),
    "text" => code { kv.incr("s") },
    "ttl" => code { kv.set("b", 1, ttl_ms: -1.5) }
  }
end
"#;
    poly(PolyLang::Ruby, "keep.rb", src).await;
}

#[tokio::test]
async fn php_keeps() {
    let src = r"<?php
return function (array $input, array $ctx) {
    $code = function (callable $call) {
        try { $call(); } catch (BlokError $e) { return $e->code; }
    };
    $kv = $ctx['kv'];
    $kv->set('a', ['n' => 1, 'text' => 'olá'], ttlMs: 60000);
    $a = $kv->get('a');
    $kv->delete('a');
    $kv->set('s', 'text');
    return [
        'a' => $a,
        'gone' => $kv->get('a', fresh: true),
        'one' => $kv->incr('hits'),
        'six' => $kv->incr('hits', 5, ttlMs: 60000),
        'heard' => $kv->publish('room', ['hi' => 'olá']),
        'text' => $code(fn () => $kv->incr('s')),
        'ttl' => $code(fn () => $kv->set('b', 1, ttlMs: 0)),
    ];
};
";
    poly(PolyLang::Php, "keep.php", src).await;
}

#[tokio::test]
async fn elixir_keeps() {
    let src = r#"defmodule Keep do
  alias Blok.Kv

  def execute(_input, ctx) do
    :ok = Kv.set(ctx, "a", %{n: 1, text: "olá"}, ttl_ms: 60_000)
    a = Kv.get(ctx, "a")
    :ok = Kv.delete(ctx, "a")
    :ok = Kv.set(ctx, "s", "text")

    %{
      "a" => a,
      "gone" => Kv.get(ctx, "a", fresh: true),
      "one" => Kv.incr(ctx, "hits"),
      "six" => Kv.incr(ctx, "hits", 5, ttl_ms: 60_000),
      "heard" => Kv.publish(ctx, "room", %{hi: "olá"}),
      "text" => code(fn -> Kv.incr(ctx, "s") end),
      "ttl" => code(fn -> Kv.set(ctx, "b", 1, ttl_ms: -1.5) end)
    }
  end

  defp code(call) do
    call.()
  rescue
    e in Blok.Error -> e.code
  end
end
"#;
    poly(PolyLang::Elixir, "keep.ex", src).await;
}

#[tokio::test]
async fn go_keeps() {
    let src = r#"package keep

import (
	"errors"

	"blokworker/blok"
)

func code(err error) string {
	var known *blok.Error
	errors.As(err, &known)
	return known.Code()
}

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	kv := blok.Kv(ctx)
	if err := kv.Set("a", map[string]any{"n": 1, "text": "olá"}, 60_000); err != nil {
		return nil, err
	}
	a, err := kv.Get("a")
	if err != nil {
		return nil, err
	}
	if err := errors.Join(kv.Delete("a"), kv.Set("s", "text")); err != nil {
		return nil, err
	}
	gone, e1 := kv.GetFresh("a")
	one, e2 := kv.Incr("hits", 1)
	six, e3 := kv.Incr("hits", 5, 60_000)
	heard, e4 := kv.Publish("room", map[string]any{"hi": "olá"})
	if err := errors.Join(e1, e2, e3, e4); err != nil {
		return nil, err
	}
	_, text := kv.Incr("s", 1)
	return map[string]any{
		"a": a, "gone": gone, "one": one, "six": six, "heard": heard,
		"text": code(text), "ttl": code(kv.Set("b", 1, 0)),
	}, nil
}
"#;
    poly(PolyLang::Go, "keep.go", src).await;
}

#[tokio::test]
async fn rust_keeps() {
    let src = r#"use crate::blok::*;

pub fn execute(_input: Value, _ctx: Value) -> Result<Value, NodeError> {
    kv().set_for("a", json!({ "n": 1, "text": "olá" }), 60_000)?;
    let a = kv().get("a")?;
    kv().delete("a")?;
    kv().set("s", "text")?;
    Ok(json!({
        "a": a,
        "gone": kv().get_fresh("a")?,
        "one": kv().incr("hits", 1)?,
        "six": kv().incr_for("hits", 5, 60_000)?,
        "heard": kv().publish("room", json!({ "hi": "olá" }))?,
        "text": kv().incr("s", 1).unwrap_err().code,
        "ttl": kv().set_for("b", 1, 0).unwrap_err().code,
    }))
}
"#;
    poly(PolyLang::Rust, "keep.rs", src).await;
}

#[tokio::test]
async fn java_keeps() {
    let src = r#"import blok.Blok;
import blok.BlokError;
import java.util.LinkedHashMap;
import java.util.Map;

public final class Keep {
    private static String code(Runnable call) {
        try {
            call.run();
            return null;
        } catch (BlokError e) {
            return e.getCode();
        }
    }

    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        Blok.Kv kv = Blok.kv(ctx);
        Map<String, Object> out = new LinkedHashMap<>();
        kv.set("a", Map.of("n", 1, "text", "olá"), 60_000);
        out.put("a", kv.get("a"));
        kv.delete("a");
        kv.set("s", "text");
        out.put("gone", kv.getFresh("a"));
        out.put("one", kv.incr("hits"));
        out.put("six", kv.incr("hits", 5, 60_000));
        out.put("heard", kv.publish("room", Map.of("hi", "olá")));
        out.put("text", code(() -> kv.incr("s")));
        out.put("ttl", code(() -> kv.set("b", 1, 0)));
        return out;
    }
}
"#;
    poly(PolyLang::Java, "keep.java", src).await;
}

#[tokio::test]
async fn kotlin_keeps() {
    let src = r#"import blok.Blok
import blok.BlokError

private fun code(call: () -> Unit): String? = try { call(); null } catch (e: BlokError) { e.code }

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    val kv = Blok.kv(ctx)
    kv.set("a", mapOf("n" to 1, "text" to "olá"), 60_000)
    val a = kv.get("a")
    kv.delete("a")
    kv.set("s", "text")
    return mapOf(
        "a" to a,
        "gone" to kv.getFresh("a"),
        "one" to kv.incr("hits"),
        "six" to kv.incr("hits", 5, 60_000),
        "heard" to kv.publish("room", mapOf("hi" to "olá")),
        "text" to code { kv.incr("s") },
        "ttl" to code { kv.set("b", 1, 0) },
    )
}
"#;
    poly(PolyLang::Kotlin, "keep.kt", src).await;
}

#[tokio::test]
async fn csharp_keeps() {
    let src = r#"using System.Text.Json.Nodes;

public static class Keep
{
    private static string? Code(Action call)
    {
        try { call(); return null; } catch (BlokError e) { return e.Code; }
    }

    public static object Execute(JsonObject input, JsonObject ctx)
    {
        Blok.Kv.Set("a", new { n = 1, text = "olá" }, ttlMs: 60_000);
        var a = Blok.Kv.Get("a");
        Blok.Kv.Delete("a");
        Blok.Kv.Set("s", "text");
        return new
        {
            a,
            gone = Blok.Kv.Get("a", fresh: true),
            one = Blok.Kv.Incr("hits"),
            six = Blok.Kv.Incr("hits", 5, ttlMs: 60_000),
            heard = Blok.Kv.Publish("room", new { hi = "olá" }),
            text = Code(() => Blok.Kv.Incr("s")),
            ttl = Code(() => Blok.Kv.Set("b", 1, ttlMs: 0)),
        };
    }
}
"#;
    poly(PolyLang::CSharp, "keep.cs", src).await;
}

#[tokio::test]
async fn swift_keeps() {
    let src = r#"import Blok
import Foundation

private func code(_ call: () throws -> Void) -> Any {
    do { try call() } catch { return (error as? BlokError)?.code ?? NSNull() }
    return NSNull()
}

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let kv = Kv(ctx)
    try kv.set("a", ["n": 1, "text": "olá"], ttlMs: 60_000)
    let a = try kv.get("a")
    try kv.delete("a")
    try kv.set("s", "text")
    return [
        "a": a ?? NSNull(),
        "gone": try kv.get("a", fresh: true) ?? NSNull(),
        "one": try kv.incr("hits"),
        "six": try kv.incr("hits", 5, ttlMs: 60_000),
        "heard": try kv.publish("room", ["hi": "olá"]),
        "text": code { _ = try kv.incr("s") },
        "ttl": code { try kv.set("b", 1, ttlMs: 0) },
    ]
}
"#;
    poly(PolyLang::Swift, "keep.swift", src).await;
}

#[tokio::test]
async fn dart_keeps() {
    let src = r"import 'package:blok/blok.dart';

Future<String?> code(Future<Object?> Function() call) async {
  try {
    await call();
    return null;
  } on BlokError catch (error) {
    return error.code;
  }
}

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final kv = Kv(ctx);
  await kv.set('a', {'n': 1, 'text': 'olá'}, ttlMs: 60000);
  final a = await kv.get('a');
  await kv.delete('a');
  await kv.set('s', 'text');
  return {
    'a': a,
    'gone': await kv.get('a', fresh: true),
    'one': await kv.incr('hits'),
    'six': await kv.incr('hits', by: 5, ttlMs: 60000),
    'heard': await kv.publish('room', {'hi': 'olá'}),
    'text': await code(() => kv.incr('s')),
    'ttl': await code(() async => kv.set('b', 1, ttlMs: 0)),
  };
}
";
    poly(PolyLang::Dart, "keep.dart", src).await;
}
