//! BLOK-184 in every polyglot language: a handler that returns ~21 MB, over the worker protocol's
//! 16 MiB line limit, fails once with the non-retryable `output_too_large`, a request running
//! beside it on the same worker still answers, and that worker serves the next request.
//!
//! Interpreted languages (Ruby, PHP, Elixir) run whenever their toolchain is installed; compiled
//! ones build a worker first and run only with `BLOK_POLYGLOT_E2E=1` (`BLOK_POLYGLOT_REQUIRE`
//! turns a skip into a failure, as in `polyglot_e2e.rs`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use blok_domain::error::CODE_OUTPUT_TOO_LARGE;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{NodeContext, NoopLogger};
use blok_triggers::{
    POLYGLOT_REQUIRE_ENV, PersistentLocalWorker, PolyHandler, PolyLang, discover_poly_handler,
    polyglot_required, prepare_poly_workers,
};
use serde_json::{Value, json};

const NODE: &str = "demo/big@1";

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

fn skip(lang: &str, why: &str) {
    assert!(
        !polyglot_required(lang),
        "{lang} is required by {POLYGLOT_REQUIRE_ENV} but {why}"
    );
    eprintln!("skip {lang}: {why}");
}

/// One worker process of `lang` for `src`, or `None` when it cannot run here.
async fn pool(
    lang: PolyLang,
    file: &str,
    probes: &[(&str, &str)],
    src: &str,
) -> Option<(Arc<PersistentLocalWorker>, PathBuf)> {
    let slug = lang.slug();
    let scripted = matches!(lang, PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir);
    if !scripted && std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        skip(slug, "compiled workers are off (set BLOK_POLYGLOT_E2E=1)");
        return None;
    }
    if !toolchain_ready(probes) {
        skip(slug, "its toolchain is not installed");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("blok-big-{slug}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/big");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join("big.contract.json"), "{}").unwrap();
    std::fs::write(node_dir.join(file), src).unwrap();
    let (found, path) = discover_poly_handler(&node_dir.join("big.contract.json")).unwrap();
    assert_eq!(found, lang);
    let handlers = [PolyHandler {
        lang,
        node_id: NODE.to_owned(),
        path: path.clone(),
        types: None,
    }];
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let Some(Ok(launch)) = workers.get(&lang) else {
        panic!("{slug} worker failed to prepare: {:?}", workers.get(&lang));
    };
    let pool = PersistentLocalWorker::with_pool_size(Arc::clone(launch), 1);
    Some((Arc::new(pool), path))
}

async fn call(
    pool: &PersistentLocalWorker,
    path: &std::path::Path,
    input: Value,
) -> Result<Value, BlokError> {
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let ctx = NodeContext::new(
        NodeContract::new(NODE, open(), open()),
        Arc::new(NoopLogger),
    );
    let run = pool.execute(NODE, path, &input, &ctx);
    tokio::time::timeout(Duration::from_mins(1), run)
        .await
        .expect("the request hung")
}

async fn too_large_keeps_the_worker(
    lang: PolyLang,
    file: &str,
    probes: &[(&str, &str)],
    src: &str,
) {
    let Some((pool, path)) = pool(lang, file, probes, src).await else {
        return;
    };
    let slug = lang.slug();
    let first = call(&pool, &path, json!({})).await.unwrap();
    let pid = first["pid"].as_u64().unwrap();
    let (beside, beside_path) = (Arc::clone(&pool), path.clone());
    let slow =
        tokio::spawn(async move { call(&beside, &beside_path, json!({ "slow": true })).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let err = call(&pool, &path, json!({ "big": true }))
        .await
        .unwrap_err();
    assert_eq!(err.code, CODE_OUTPUT_TOO_LARGE, "{slug}: {err:?}");
    assert!(!err.retryable, "{slug}");
    let slow = slow.await.unwrap().unwrap();
    assert_eq!(
        slow["pid"].as_u64(),
        Some(pid),
        "{slug}: the request beside it"
    );
    let next = call(&pool, &path, json!({})).await.unwrap();
    assert_eq!(
        next["pid"].as_u64(),
        Some(pid),
        "{slug}: the worker was kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn go_output_too_large() {
    let src = r#"package big

import (
	"os"
	"strings"
	"time"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	if input["slow"] == true {
		time.Sleep(time.Second)
	}
	if input["big"] == true {
		return map[string]any{"big": strings.Repeat("x", 21000000)}, nil
	}
	return map[string]any{"pid": os.Getpid()}, nil
}
"#;
    too_large_keeps_the_worker(PolyLang::Go, "big.go", &[("go", "version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_output_too_large() {
    let src = r#"use serde_json::{json, Value};

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    if input["slow"] == true {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    if input["big"] == true {
        return Ok(json!({ "big": "x".repeat(21_000_000) }));
    }
    Ok(json!({ "pid": std::process::id() }))
}
"#;
    too_large_keeps_the_worker(PolyLang::Rust, "big.rs", &[("cargo", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn java_output_too_large() {
    let src = r#"import java.util.Map;

public final class Big {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) throws Exception {
        if (Boolean.TRUE.equals(input.get("slow"))) Thread.sleep(1000);
        if (Boolean.TRUE.equals(input.get("big"))) return Map.of("big", "x".repeat(21_000_000));
        return Map.of("pid", ProcessHandle.current().pid());
    }
}
"#;
    let probes = [("java", "-version"), ("javac", "-version")];
    too_large_keeps_the_worker(PolyLang::Java, "big.java", &probes, src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kotlin_output_too_large() {
    let src = r#"fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    if (input["slow"] == true) Thread.sleep(1000)
    if (input["big"] == true) return mapOf("big" to "x".repeat(21_000_000))
    return mapOf("pid" to ProcessHandle.current().pid())
}
"#;
    let probes = [
        ("kotlinc", "-version"),
        ("java", "-version"),
        ("javac", "-version"),
    ];
    too_large_keeps_the_worker(PolyLang::Kotlin, "big.kt", &probes, src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csharp_output_too_large() {
    let src = r#"using System.Text.Json.Nodes;

public static class Big
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        if (input["slow"]?.GetValue<bool>() == true) Thread.Sleep(1000);
        if (input["big"]?.GetValue<bool>() == true) return new Dictionary<string, object?> { ["big"] = new string('x', 21_000_000) };
        return new Dictionary<string, object?> { ["pid"] = Environment.ProcessId };
    }
}
"#;
    too_large_keeps_the_worker(PolyLang::CSharp, "big.cs", &[("dotnet", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elixir_output_too_large() {
    let src = r#"
defmodule Big do
  def execute(input, _ctx) do
    if input["slow"] == true, do: Process.sleep(1000)

    if input["big"] == true do
      %{"big" => String.duplicate("x", 21_000_000)}
    else
      %{"pid" => String.to_integer(System.pid())}
    end
  end
end
"#;
    too_large_keeps_the_worker(PolyLang::Elixir, "big.ex", &[("elixir", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ruby_output_too_large() {
    let src = r#"
def execute(input, ctx)
  sleep 1 if input["slow"]
  return { "big" => "x" * 21_000_000 } if input["big"]
  { "pid" => Process.pid }
end
"#;
    too_large_keeps_the_worker(PolyLang::Ruby, "big.rb", &[("ruby", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn php_output_too_large() {
    let src = r"<?php
return function (array $input, array $ctx) {
    if (!empty($input['slow'])) sleep(1);
    if (!empty($input['big'])) return ['big' => str_repeat('x', 21000000)];
    return ['pid' => getmypid()];
};
";
    too_large_keeps_the_worker(PolyLang::Php, "big.php", &[("php", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swift_output_too_large() {
    let src = r#"import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    if input["slow"] as? Bool == true { Thread.sleep(forTimeInterval: 1) }
    if input["big"] as? Bool == true { return ["big": String(repeating: "x", count: 21_000_000)] }
    return ["pid": Int(ProcessInfo.processInfo.processIdentifier)]
}
"#;
    too_large_keeps_the_worker(PolyLang::Swift, "big.swift", &[("swift", "--version")], src).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dart_output_too_large() {
    let src = r"import 'dart:io';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  if (input['slow'] == true) await Future.delayed(const Duration(seconds: 1));
  if (input['big'] == true) return {'big': 'x' * 21000000};
  return {'pid': pid};
}
";
    too_large_keeps_the_worker(PolyLang::Dart, "big.dart", &[("dart", "--version")], src).await;
}
