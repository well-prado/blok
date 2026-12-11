//! End-to-end proof that every polyglot language runs node handlers on one persistent worker:
//! output and `ctx.nodeId` round-trip, a declared business error keeps its code, user stdout never
//! corrupts the protocol, and the worker PID survives the error.
//!
//! Interpreted languages (Ruby, PHP, Elixir) run whenever their toolchain is installed. Compiled
//! ones (Go, Rust, Swift, Java, Kotlin, C#, Dart) build a worker first and run only with
//! `BLOK_POLYGLOT_E2E=1`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::EngineBuilder;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, PolyHandler, PolyLang, discover_poly_handler,
    prepare_poly_workers,
};
use serde_json::json;

const NODE_ID: &str = "demo/greet@1";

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

fn contract() -> NodeContract {
    let mut input = BTreeMap::new();
    input.insert("name".to_owned(), JsonSchema::kind("string"));
    let mut output = BTreeMap::new();
    output.insert("greeting".to_owned(), JsonSchema::kind("string"));
    output.insert("node".to_owned(), JsonSchema::kind("string"));
    output.insert("pid".to_owned(), JsonSchema::kind("integer"));
    let mut contract = NodeContract::new(
        NODE_ID,
        JsonSchema::object(input, vec!["name".to_owned()]),
        JsonSchema::object(
            output,
            vec!["greeting".to_owned(), "node".to_owned(), "pid".to_owned()],
        )
        .closed(),
    );
    contract.errors.push("forbidden_name".to_owned());
    contract
}

async fn exercise(
    lang: PolyLang,
    file: &str,
    source: &str,
    probes: &[(&str, &str)],
    compiled: bool,
) {
    if compiled && std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        eprintln!(
            "skip {}: set BLOK_POLYGLOT_E2E=1 to build compiled workers",
            lang.slug()
        );
        return;
    }
    if !toolchain_ready(probes) {
        eprintln!("skip {}: toolchain not installed", lang.slug());
        return;
    }
    let dir =
        std::env::temp_dir().join(format!("blok-poly-{}-{}", lang.slug(), std::process::id()));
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
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract(),
            launch,
            path,
            pool,
        )))
        .build()
        .unwrap();

    let first = engine
        .call(NODE_ID, json!({ "name": "Ada" }))
        .await
        .unwrap();
    assert_eq!(first["greeting"], "Hello, Ada!", "{} output", lang.slug());
    assert_eq!(first["node"], NODE_ID, "{} ctx.nodeId", lang.slug());
    let err = engine
        .call(NODE_ID, json!({ "name": "bad" }))
        .await
        .unwrap_err();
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
    let after = engine
        .call(NODE_ID, json!({ "name": "Grace" }))
        .await
        .unwrap();
    assert_eq!(after["greeting"], "Hello, Grace!");
    assert_eq!(
        first["pid"],
        after["pid"],
        "{} worker must survive and be reused",
        lang.slug()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ruby_handler_runs_on_persistent_worker() {
    let src = r#"
def execute(input, ctx)
  puts "ruby debug log must go to stderr"
  raise BlokError.new("forbidden_name", "forbidden name") if input["name"] == "bad"
  { "greeting" => "Hello, #{input["name"]}!", "node" => ctx["nodeId"], "pid" => Process.pid }
end
"#;
    exercise(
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
    return ['greeting' => "Hello, {$input['name']}!", 'node' => $ctx['nodeId'], 'pid' => getmypid()];
};
"#;
    exercise(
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
    %{"greeting" => "Hello, #{input["name"]}!", "node" => ctx["nodeId"], "pid" => String.to_integer(System.pid())}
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
	return map[string]any{"greeting": "Hello, " + name + "!", "node": ctx["nodeId"], "pid": os.Getpid()}, nil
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
    Ok(json!({ "greeting": format!("Hello, {name}!"), "node": ctx["nodeId"], "pid": std::process::id() }))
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
    return ["greeting": "Hello, \(name)!", "node": ctx["nodeId"] as? String ?? "", "pid": Int(ProcessInfo.processInfo.processIdentifier)]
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
    let src = r#"import java.util.Map;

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

    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        System.out.println("java debug log must go to stderr");
        String name = String.valueOf(input.get("name"));
        if (name.equals("bad")) throw new NodeError("forbidden_name", "forbidden name");
        return Map.of("greeting", "Hello, " + name + "!", "node", ctx.get("nodeId"), "pid", ProcessHandle.current().pid());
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
    return mapOf("greeting" to "Hello, $name!", "node" to ctx["nodeId"], "pid" to ProcessHandle.current().pid())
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
        return new Dictionary<string, object?>
        {
            ["greeting"] = $"Hello, {name}!",
            ["node"] = ctx["nodeId"]?.GetValue<string>(),
            ["pid"] = Environment.ProcessId,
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
    let src = r"import 'dart:io';

class NodeError implements Exception {
  final String code;
  final String message;
  // No toString override: the worker must still report `message`.
  NodeError(this.code, this.message);
}

Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {
  print('dart debug log must go to stderr');
  final name = input['name'] as String? ?? '';
  if (name == 'bad') throw NodeError('forbidden_name', 'forbidden name');
  return {'greeting': 'Hello, $name!', 'node': ctx['nodeId'], 'pid': pid};
}
";
    exercise(
        PolyLang::Dart,
        "greet.dart",
        src,
        &[("dart", "--version")],
        true,
    )
    .await;
}
