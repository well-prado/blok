//! Types generated from the contract (BLOK-91): a typed handler builds and runs on its compiled
//! worker, and one that reads a field its contract does not have fails at build time with the
//! compiler's message pointing at the user's own file. Go and Java run with `BLOK_POLYGLOT_E2E=1`
//! and their toolchain; Kotlin, C#, Swift and Dart compile the generated types whenever their
//! toolchain is installed; RBS is parsed when `rbs` is.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use blok_domain::{NodeContract, NodeTypes};
use blok_engine::{Engine, EngineBuilder};
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, PolyHandler, PolyLang, prepare_poly_workers,
    type_files,
};
use serde_json::json;

const NODE_ID: &str = "demo/greet@1";

fn contract() -> NodeContract {
    serde_json::from_value(json!({
        "id": NODE_ID,
        "input": {"type": "object", "required": ["name"], "properties": {
            "name": {"type": "string"},
            "times": {"type": "integer"},
            "tags": {"type": "array", "items": {"type": "object", "required": ["label"],
                "properties": {"label": {"type": "string"}}}}
        }},
        "output": {"type": "object", "additionalProperties": false, "required": ["greeting", "count"],
            "properties": {"greeting": {"type": "string"}, "count": {"type": "integer"},
                "labels": {"type": "array", "items": {"type": "string"}}}},
        "errors": ["forbidden_name"]
    }))
    .unwrap()
}

fn has(program: &str, arg: &str) -> bool {
    std::process::Command::new(program)
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success())
}

fn compiled_enabled(lang: PolyLang, program: &str, arg: &str) -> bool {
    if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        eprintln!("skip {}: set BLOK_POLYGLOT_E2E=1", lang.slug());
        return false;
    }
    if !has(program, arg) {
        eprintln!("skip {}: toolchain not installed", lang.slug());
        return false;
    }
    true
}

/// A project holding one handler file, and its `PolyHandler` with the contract's types.
fn project(lang: PolyLang, case: &str, file: &str, source: &str) -> (PathBuf, PolyHandler) {
    let dir = std::env::temp_dir().join(format!(
        "blok-types-{}-{case}-{}",
        lang.slug(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/greet");
    std::fs::create_dir_all(&node_dir).unwrap();
    let path = node_dir.join(file);
    std::fs::write(&path, source).unwrap();
    let handler = PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path,
        types: Some(Arc::new(NodeTypes::of(&contract()))),
    };
    (dir, handler)
}

async fn engine_for(dir: &Path, handler: PolyHandler) -> Engine {
    engine_with(contract(), dir, handler).await
}

async fn engine_with(contract: NodeContract, dir: &Path, handler: PolyHandler) -> Engine {
    let workers = prepare_poly_workers(dir, std::slice::from_ref(&handler)).await;
    let launch = match workers.get(&handler.lang) {
        Some(Ok(launch)) => Arc::clone(launch),
        Some(Err(err)) => panic!("{} worker failed: {err}", handler.lang.slug()),
        None => panic!("no worker"),
    };
    let node = LocalScriptNodeHandler::new(
        contract,
        launch,
        handler.path,
        Arc::new(LocalWorkerPool::new()),
    );
    EngineBuilder::new().node(Arc::new(node)).build().unwrap().0
}

/// The typed handler answers through the contract, and its declared error keeps its code.
async fn prove_typed(dir: &Path, handler: PolyHandler) {
    let lang = handler.lang;
    let engine = engine_for(dir, handler).await;
    let input = json!({"name": "Ada", "times": 2, "tags": [{"label": "a"}, {"label": "b"}]});
    let out = engine.call(NODE_ID, input).await.unwrap();
    assert_eq!(
        out,
        json!({"greeting": "Hello, Ada!", "count": 2, "labels": ["a", "b"]}),
        "{lang:?}"
    );
    let out = engine.call(NODE_ID, json!({"name": "Bo"})).await.unwrap();
    assert_eq!(
        out,
        json!({"greeting": "Hello, Bo!", "count": 1}),
        "{lang:?}"
    );
    let err = engine
        .call(NODE_ID, json!({"name": "root"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "forbidden_name", "{lang:?}: {err}");
}

/// A handler reading a field the contract does not have fails to build, naming its own file.
async fn prove_wrong_field_fails(dir: &Path, handler: PolyHandler, field: &str) {
    let lang = handler.lang;
    let path = handler.path.display().to_string();
    let workers = prepare_poly_workers(dir, &[handler]).await;
    let Some(Err(err)) = workers.get(&lang) else {
        panic!("{lang:?}: a handler reading `{field}` must not build");
    };
    assert_eq!(err.code, "node_build_failed", "{err}");
    assert!(err.message.contains(&path), "{lang:?}: {}", err.message);
    assert!(err.message.contains(field), "{lang:?}: {}", err.message);
}

/// A field the output requires and may be null reaches the workflow as null (BLOK-655), and a whole
/// number past 2^53 as it was sent, in a field the contract types and in one it leaves open
/// (BLOK-659).
async fn prove_nulls_and_long_numbers(lang: PolyLang, file: &str, source: &str) {
    let contract: NodeContract = serde_json::from_value(json!({
        "id": NODE_ID,
        "input": {"type": "object", "required": ["cents", "open"], "properties": {
            "cents": {"type": "integer"}, "open": {}}},
        "output": {"type": "object", "additionalProperties": false,
            "required": ["cents", "open", "nickname"],
            "properties": {"cents": {"type": "integer"}, "open": {},
                "nickname": {"type": ["string", "null"]}, "note": {"type": "string"}}}
    }))
    .unwrap();
    let (dir, mut handler) = project(lang, "nulls", file, source);
    handler.types = Some(Arc::new(NodeTypes::of(&contract)));
    let engine = engine_with(contract, &dir, handler).await;
    for cents in [990_i64, 9_007_199_254_740_993, -9_007_199_254_740_993] {
        let input = json!({"cents": cents, "open": [cents, 0.5]});
        let out = engine.call(NODE_ID, input).await.unwrap();
        let expected = json!({"cents": cents, "open": [cents, 0.5], "nickname": null});
        assert_eq!(out, expected, "{lang:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn go_answers_nulls_and_long_numbers() {
    if !compiled_enabled(PolyLang::Go, "go", "version") {
        return;
    }
    let source = r#"package greet

import "blokworker/blok"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	cents, whole := blok.Int(input["cents"])
	if !whole {
		return nil, blok.NewError("not_whole", "cents")
	}
	return map[string]any{"cents": cents, "open": input["open"], "nickname": nil}, nil
}
"#;
    prove_nulls_and_long_numbers(PolyLang::Go, "greet.go", source).await;
}

#[tokio::test]
async fn csharp_answers_nulls_and_long_numbers() {
    if !compiled_enabled(PolyLang::CSharp, "dotnet", "--version") {
        return;
    }
    let source = r"using System.Text.Json.Nodes;

public static class Handler
{
    public static object Execute(JsonObject json, JsonObject ctx)
    {
        var input = Input.From(json);
        return new Output(Cents: input.Cents, Open: input.Open, Nickname: null);
    }
}
";
    prove_nulls_and_long_numbers(PolyLang::CSharp, "greet.cs", source).await;
}

#[tokio::test]
async fn swift_answers_nulls_and_long_numbers() {
    if !compiled_enabled(PolyLang::Swift, "swift", "--version") {
        return;
    }
    let source = r"func execute(_ json: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let input = try Input.from(json)
    return try Output(cents: input.cents, nickname: nil, open_: input.open_).toMap()
}
";
    prove_nulls_and_long_numbers(PolyLang::Swift, "greet.swift", source).await;
}

const GO_TYPED: &str = r#"package greet

func Execute(input Input, ctx map[string]any) (Output, error) {
	if input.Name == "root" {
		return Output{}, Fail(ErrForbiddenName, "forbidden name")
	}
	count := int64(1)
	if input.Times != nil {
		count = *input.Times
	}
	var labels []string
	for _, tag := range input.Tags {
		labels = append(labels, tag.Label)
	}
	return Output{Greeting: "Hello, " + input.Name + "!", Count: count, Labels: labels}, nil
}
"#;

#[tokio::test]
async fn go_typed_handler_runs_and_a_wrong_field_fails_the_build() {
    if !compiled_enabled(PolyLang::Go, "go", "version") {
        return;
    }
    let (dir, handler) = project(PolyLang::Go, "ok", "greet.go", GO_TYPED);
    prove_typed(&dir, handler).await;
    let broken = GO_TYPED.replace("input.Name == \"root\"", "input.Nmae == \"root\"");
    let (bad_dir, handler) = project(PolyLang::Go, "bad", "greet.go", &broken);
    prove_wrong_field_fails(&bad_dir, handler, "Nmae").await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bad_dir);
}

const JAVA_TYPED: &str = r#"import java.util.List;
import java.util.Map;

public final class Greet {
    public static Output execute(Input input, Map<String, Object> ctx) {
        if (input.name().equals("root")) throw ErrorCode.FORBIDDEN_NAME.fail("forbidden name");
        long count = input.times() == null ? 1 : input.times();
        List<String> labels = input.tags() == null ? null : input.tags().stream().map(InputTagsItem::label).toList();
        return new Output(count, "Hello, " + input.name() + "!", labels);
    }
}
"#;

#[tokio::test]
async fn java_typed_handler_runs_and_a_wrong_field_fails_the_build() {
    if !compiled_enabled(PolyLang::Java, "javac", "-version") {
        return;
    }
    let (dir, handler) = project(PolyLang::Java, "ok", "Greet.java", JAVA_TYPED);
    prove_typed(&dir, handler).await;
    let broken = JAVA_TYPED.replace("input.name().equals", "input.nmae().equals");
    let (bad_dir, handler) = project(PolyLang::Java, "bad", "Greet.java", &broken);
    prove_wrong_field_fails(&bad_dir, handler, "nmae").await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bad_dir);
}

const DART_TYPED: &str = r"import '../../../.blok/types/dart/demo/greet_v1/types.dart';

class NodeError implements Exception {
  final String code;
  final String message;
  NodeError(this.code, this.message);

  @override
  String toString() => message;
}

Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {
  final typed = Input.fromJson(input);
  if (typed.name == 'root') throw NodeError(ErrorCode.forbiddenName, 'forbidden name');
  final labels = typed.tags?.map((t) => t.label).toList();
  return Output(greeting: 'Hello, ${typed.name}!', count: typed.times ?? 1, labels: labels).toJson();
}
";

#[tokio::test]
async fn dart_handler_decodes_its_input_and_a_wrong_field_fails_the_build() {
    if !compiled_enabled(PolyLang::Dart, "dart", "--version") {
        return;
    }
    let (dir, handler) = project(PolyLang::Dart, "ok", "greet.dart", DART_TYPED);
    prove_typed(&dir, handler).await;
    let broken = DART_TYPED.replace("typed.name == 'root'", "typed.nmae == 'root'");
    let (bad_dir, handler) = project(PolyLang::Dart, "bad", "greet.dart", &broken);
    prove_wrong_field_fails(&bad_dir, handler, "nmae").await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bad_dir);
}

/// Writes the generated files of `lang` into a scratch directory and runs `command` there.
fn compile_generated(
    lang: PolyLang,
    package: Option<&str>,
    extra: &[(&str, &str)],
    command: &[&str],
) {
    let dir = std::env::temp_dir().join(format!("blok-gen-{}-{}", lang.slug(), std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let types = NodeTypes::of(&contract());
    for (name, text) in type_files(lang, &types, package) {
        std::fs::write(dir.join(name), text).unwrap();
    }
    for (name, text) in extra {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let out = std::process::Command::new(command[0])
        .args(&command[1..])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{lang:?} generated types do not compile:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kotlin_types_compile_when_kotlinc_is_installed() {
    if !has("kotlinc", "-version") {
        eprintln!("skip kotlin: kotlinc not installed");
        return;
    }
    compile_generated(
        PolyLang::Kotlin,
        Some("h0"),
        &[],
        &["kotlinc", "BlokTypes.kt", "-d", "out"],
    );
}

#[test]
fn dart_types_compile_when_dart_is_installed() {
    if !has("dart", "--version") {
        eprintln!("skip dart: dart not installed");
        return;
    }
    let main = "import 'types.dart';\nvoid main() {\n  final i = Input.fromJson({'name': 'a', 'times': 2, 'tags': [{'label': 'x'}]});\n  print(Output(greeting: i.name, count: i.times ?? 1).toJson());\n}\n";
    compile_generated(
        PolyLang::Dart,
        None,
        &[("main.dart", main)],
        &["dart", "analyze", "--fatal-infos", "."],
    );
}

#[test]
fn swift_types_compile_when_swiftc_is_installed() {
    if !has("swiftc", "--version") {
        eprintln!("skip swift: swiftc not installed");
        return;
    }
    compile_generated(
        PolyLang::Swift,
        None,
        &[],
        &[
            "swiftc",
            "-parse-as-library",
            "-typecheck",
            "BlokTypes.swift",
        ],
    );
}

#[test]
fn csharp_types_compile_when_dotnet_is_installed() {
    if !has("dotnet", "--version") {
        eprintln!("skip csharp: dotnet not installed");
        return;
    }
    let project = "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Library</OutputType><TargetFramework>net8.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><TreatWarningsAsErrors>true</TreatWarningsAsErrors></PropertyGroup></Project>";
    compile_generated(
        PolyLang::CSharp,
        Some("H0"),
        &[("Types.csproj", project)],
        &["dotnet", "build", "--nologo", "-v", "q"],
    );
}

#[test]
fn ruby_rbs_parses_when_rbs_is_installed() {
    if !has("rbs", "--version") {
        eprintln!("skip ruby: rbs not installed");
        return;
    }
    compile_generated(PolyLang::Ruby, None, &[], &["rbs", "parse", "types.rbs"]);
}

#[test]
fn php_types_parse_when_php_is_installed() {
    if !has("php", "--version") {
        eprintln!("skip php: php not installed");
        return;
    }
    compile_generated(PolyLang::Php, None, &[], &["php", "-l", "types.php"]);
}
