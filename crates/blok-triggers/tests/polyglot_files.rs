//! Two nodes of one language, each with a helper file of the same name beside its handler
//! (BLOK-656, BLOK-658), and a module of `lib/` both share: each node runs its own helper, an
//! accent crosses the worker both ways (BLOK-653), and an edited helper or module reaches the next
//! worker (BLOK-657). See `support/poly.rs` for what runs where.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use blok_domain::NodeContract;
use blok_engine::{Engine, EngineBuilder};
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PolyHandler, PolyLang, WorkerLaunch,
    prepare_poly_workers,
};
use serde_json::json;

#[path = "support/poly.rs"]
mod support;

#[derive(Clone, Copy)]
enum Lang {
    Poly(PolyLang),
    Script(LocalWorkerKind),
}

/// The sources of a language: `RATE` is a node's own number, `NODE` its name (`A`, `B`), `BASE`
/// the shared module's.
struct Files {
    lang: Lang,
    ext: &'static str,
    handler: &'static str,
    helper: (&'static str, &'static str),
    module: (&'static str, &'static str),
}

struct Project {
    dir: PathBuf,
    files: Files,
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Tests of one language run at once, each in a folder of its own.
static MADE: AtomicUsize = AtomicUsize::new(0);

fn id(node: &str) -> String {
    format!("demo/{node}@1")
}

impl Project {
    fn new(files: Files) -> Option<Self> {
        let slug = match files.lang {
            Lang::Poly(lang) if support::has_poly(lang) => lang.slug(),
            Lang::Script(kind) if support::has_script(kind) => files.ext,
            _ => return None,
        };
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        let name = format!("blok-files-é-{slug}-{}-{made}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        let project = Self { dir, files };
        for node in ["a", "b"] {
            let contract = json!({ "id": id(node), "uses": { "modules": ["demo/base@1"] } });
            let file = format!("nodes/v1/{node}/{node}.contract.json");
            project.write(&file, &contract.to_string());
            let handler = project.files.handler.replace("NODE", &node.to_uppercase());
            project.write(
                &format!("nodes/v1/{node}/{node}.{}", project.files.ext),
                &handler,
            );
        }
        project.write("lib/base/module.json", r#"{ "id": "demo/base@1" }"#);
        project.numbers([1, 2], 40);
        Some(project)
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn numbers(&self, rates: [i64; 2], base: i64) {
        let (name, text) = self.files.helper;
        for (node, rate) in ["a", "b"].into_iter().zip(rates) {
            let text = text
                .replace("NODE", &node.to_uppercase())
                .replace("RATE", &rate.to_string());
            self.write(&format!("nodes/v1/{node}/{name}"), &text);
        }
        let (name, text) = self.files.module;
        self.write(
            &format!("lib/base/{name}"),
            &text.replace("BASE", &base.to_string()),
        );
    }

    fn path(&self, node: &str) -> PathBuf {
        let file = format!("nodes/v1/{node}/{node}.{}", self.files.ext);
        self.dir.join(file)
    }

    async fn launch(&self) -> Arc<WorkerLaunch> {
        let lang = match self.files.lang {
            Lang::Script(kind) => return Arc::new(kind.launch()),
            Lang::Poly(lang) => lang,
        };
        let handlers = ["a", "b"].map(|node| PolyHandler {
            lang,
            node_id: id(node),
            path: self.path(node),
            types: None,
        });
        let workers = prepare_poly_workers(&self.dir, &handlers).await;
        match workers.get(&lang) {
            Some(Ok(launch)) => Arc::clone(launch),
            other => panic!("{} worker failed to prepare: {other:?}", lang.slug()),
        }
    }

    /// Both nodes on one worker.
    async fn engine(&self) -> Engine {
        let launch = self.launch().await;
        let pool = Arc::new(LocalWorkerPool::new());
        let mut engine = EngineBuilder::new();
        for node in ["a", "b"] {
            let node = LocalScriptNodeHandler::new(
                contract(&id(node)),
                Arc::clone(&launch),
                self.path(node),
                Arc::clone(&pool),
            );
            engine = engine.node(Arc::new(node));
        }
        engine.build().unwrap().0
    }

    async fn prove(&self, rates: [i64; 2], base: i64) {
        let engine = self.engine().await;
        for (node, rate) in ["a", "b"].into_iter().zip(rates) {
            let input = json!({ "name": "João 🚀" });
            let out = engine.call(&id(node), input).await.unwrap();
            assert_eq!(
                out,
                json!({ "name": "João 🚀", "sum": base + rate }),
                "{node}"
            );
        }
    }
}

fn contract(id: &str) -> NodeContract {
    serde_json::from_value(json!({
        "id": id,
        "input": { "type": "object", "required": ["name"], "properties": { "name": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["name", "sum"],
            "properties": { "name": { "type": "string" }, "sum": { "type": "integer" } } }
    }))
    .unwrap()
}

async fn each_node_has_its_own_files(files: Files) {
    let Some(project) = Project::new(files) else {
        return;
    };
    project.prove([1, 2], 40).await;
    project.numbers([3, 4], 50);
    project.prove([3, 4], 50).await;
}

const JS: Files = Files {
    lang: Lang::Script(LocalWorkerKind::NodeJs),
    ext: "mjs",
    handler: r#"import { rate } from "./helper.mjs";
import { base } from "../../../lib/base/base.mjs";
export default async function execute({ name }) {
  return { name, sum: base() + rate() };
}
"#,
    helper: ("helper.mjs", "export const rate = () => RATE;\n"),
    module: ("base.mjs", "export const base = () => BASE;\n"),
};

#[tokio::test]
async fn node() {
    each_node_has_its_own_files(JS).await;
}

#[tokio::test]
async fn bun() {
    let lang = Lang::Script(LocalWorkerKind::Bun);
    each_node_has_its_own_files(Files { lang, ..JS }).await;
}

/// The helper is imported with and without the dot, and imports the module itself.
#[tokio::test]
async fn python() {
    each_node_has_its_own_files(Files {
        lang: Lang::Script(LocalWorkerKind::Python3),
        ext: "py",
        handler: r#"from __future__ import annotations
import json
from dataclasses import dataclass

import helper
from .helper import rate

@dataclass
class Answer:
    name: str
    sum: int

def execute(input, ctx):
    from helper import base
    assert helper.rate() == rate()
    answer = Answer(json.loads(json.dumps(input["name"])), base() + rate())
    return {"name": answer.name, "sum": answer.sum}
"#,
        helper: (
            "helper.py",
            "from ....lib.base.base import base\n\ndef rate():\n    return RATE\n",
        ),
        module: ("base.py", "def base():\n    return BASE\n"),
    })
    .await;
}

#[tokio::test]
async fn ruby() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Ruby),
        ext: "rb",
        handler: r#"require_relative "helper"
require_relative "../../../lib/base/base"

def execute(input, _ctx)
  { "name" => input["name"], "sum" => base + rate + Rates::EXTRA }
end
"#,
        helper: (
            "helper.rb",
            "module Rates\n  EXTRA = 0\nend\n\ndef rate\n  RATE\nend\n",
        ),
        module: ("base.rb", "def base\n  BASE\nend\n"),
    })
    .await;
}

#[tokio::test]
async fn php() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Php),
        ext: "php",
        handler: r#"<?php
namespace Demo\NODE;

require_once __DIR__ . "/helper.php";
require_once __DIR__ . "/../../../lib/base/base.php";

return function (array $input, array $ctx): array {
    return ["name" => $input["name"], "sum" => \Demo\Base\base() + rate()];
};
"#,
        helper: (
            "helper.php",
            "<?php\nnamespace Demo\\NODE;\nfunction rate(): int { return RATE; }\n",
        ),
        module: (
            "base.php",
            "<?php\nnamespace Demo\\Base;\nfunction base(): int { return BASE; }\n",
        ),
    })
    .await;
}

#[tokio::test]
async fn elixir() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Elixir),
        ext: "ex",
        handler: r#"Code.require_file("helper.ex", __DIR__)
Code.require_file("../../../lib/base/base.ex", __DIR__)

defmodule Demo.NODE do
  def execute(input, _ctx) do
    %{"name" => input["name"], "sum" => Demo.Base.base() + Demo.NODE.Helper.rate()}
  end
end
"#,
        helper: (
            "helper.ex",
            "defmodule Demo.NODE.Helper do\n  def rate, do: RATE\nend\n",
        ),
        module: (
            "base.ex",
            "defmodule Demo.Base do\n  def base, do: BASE\nend\n",
        ),
    })
    .await;
}

#[tokio::test]
async fn go() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Go),
        ext: "go",
        handler: r#"package handler

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	return map[string]any{"name": input["name"], "sum": base() + rate()}, nil
}
"#,
        helper: (
            "helper.go",
            "package handler\n\nfunc rate() int { return RATE }\n",
        ),
        module: (
            "base.go",
            "package base\n\nfunc base() int { return BASE }\n",
        ),
    })
    .await;
}

#[tokio::test]
async fn rust() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Rust),
        ext: "rs",
        handler: r#"#[path = "helper.rs"]
mod helper;
#[path = "../../../lib/base/base.rs"]
mod base;

pub fn execute(input: Value, _ctx: Ctx) -> Result<Value, BlokError> {
    Ok(json!({ "name": input["name"], "sum": base::base() + helper::rate() }))
}
"#,
        helper: ("helper.rs", "pub fn rate() -> i64 {\n    RATE\n}\n"),
        module: ("base.rs", "pub fn base() -> i64 {\n    BASE\n}\n"),
    })
    .await;
}

#[tokio::test]
async fn swift() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Swift),
        ext: "swift",
        handler: r#"func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    return ["name": input["name"] ?? "", "sum": base() + rate()]
}
"#,
        helper: ("helper.swift", "func rate() -> Int { return RATE }\n"),
        module: ("base.swift", "func base() -> Int { return BASE }\n"),
    })
    .await;
}

#[tokio::test]
async fn java() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Java),
        ext: "java",
        handler: r#"import java.util.Map;

public final class NODEHandler {
    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        return Map.of("name", input.get("name"), "sum", Base.base() + Helper.rate());
    }
}
"#,
        helper: (
            "Helper.java",
            "public final class Helper {\n    static int rate() { return RATE; }\n}\n",
        ),
        module: (
            "Base.java",
            "package base;\n\npublic final class Base {\n    static int base() { return BASE; }\n}\n",
        ),
    })
    .await;
}

#[tokio::test]
async fn kotlin() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Kotlin),
        ext: "kt",
        handler: r#"fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? =
    mapOf("name" to input["name"], "sum" to base() + rate())
"#,
        helper: ("helper.kt", "fun rate(): Int = RATE\n"),
        module: ("base.kt", "package base\n\nfun base(): Int = BASE\n"),
    })
    .await;
}

#[tokio::test]
async fn csharp() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::CSharp),
        ext: "cs",
        handler: r#"using System.Text.Json.Nodes;

public static class Handler
{
    public static object Execute(JsonObject input, JsonObject ctx) =>
        new { name = (string?)input["name"], sum = Shared.Base() + Helper.Rate() };
}
"#,
        helper: (
            "Helper.cs",
            "public static class Helper { public static int Rate() => RATE; }\n",
        ),
        module: (
            "Shared.cs",
            "namespace Shop;\n\npublic static class Shared { public static int Base() => BASE; }\n",
        ),
    })
    .await;
}

#[tokio::test]
async fn dart() {
    each_node_has_its_own_files(Files {
        lang: Lang::Poly(PolyLang::Dart),
        ext: "dart",
        handler: r"import '../../../lib/base/base.dart';
import 'helper.dart';

Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) =>
    {'name': input['name'], 'sum': base() + rate()};
",
        helper: ("helper.dart", "int rate() => RATE;\n"),
        module: ("base.dart", "int base() => BASE;\n"),
    })
    .await;
}

/// The error a node gives when the one before it on the worker already took its names.
async fn second_node_error(files: Files) -> Option<String> {
    let project = Project::new(files)?;
    let engine = project.engine().await;
    let input = json!({ "name": "Ana" });
    engine.call(&id("a"), input.clone()).await.unwrap();
    let error = engine.call(&id("b"), input).await.unwrap_err();
    Some(error.to_string())
}

fn names_both(error: &str, project_files: [&str; 2]) {
    assert!(error.contains("invalid_handler"), "{error}");
    for file in project_files {
        assert!(error.contains(Path::new(file).to_str().unwrap()), "{error}");
    }
}

/// PHP and Elixir have one table of names for the whole worker: the second file that declares a
/// name is refused, with both files in the error, and never runs the other node's code.
#[tokio::test]
async fn php_refuses_a_name_two_nodes_declare() {
    let error = second_node_error(Files {
        lang: Lang::Poly(PolyLang::Php),
        ext: "php",
        handler: r#"<?php
require_once __DIR__ . "/helper.php";
return fn (array $input, array $ctx): array => ["name" => $input["name"], "sum" => rate()];
"#,
        helper: (
            "helper.php",
            "<?php\nfunction rate(): int { return RATE; }\n",
        ),
        module: ("unused.php", ""),
    })
    .await;
    if let Some(error) = error {
        names_both(&error, ["a/helper.php", "b/helper.php"]);
    }
}

#[tokio::test]
async fn elixir_refuses_a_name_two_nodes_define() {
    let error = second_node_error(Files {
        lang: Lang::Poly(PolyLang::Elixir),
        ext: "ex",
        handler: r#"Code.require_file("helper.ex", __DIR__)

defmodule Demo.NODE do
  def execute(input, _ctx), do: %{"name" => input["name"], "sum" => Helper.rate()}
end
"#,
        helper: (
            "helper.ex",
            "defmodule Helper do\n  def rate, do: RATE\nend\n",
        ),
        module: ("unused.ex", ""),
    })
    .await;
    if let Some(error) = error {
        names_both(&error, ["a/helper.ex", "b/helper.ex"]);
    }
}

/// A file two Elixir nodes require does not compile: both answer the compiler's error, at every
/// call. Elixir left the second one waiting for the first without end.
#[tokio::test]
async fn elixir_answers_a_broken_shared_file_at_every_call() {
    let project = Project::new(Files {
        lang: Lang::Poly(PolyLang::Elixir),
        ext: "ex",
        handler: r#"Code.require_file("../../../lib/base/base.ex", __DIR__)

defmodule Demo.NODE do
  def execute(input, _ctx), do: %{"name" => input["name"], "sum" => Demo.Base.base()}
end
"#,
        helper: ("helper.ex", ""),
        module: ("base.ex", "defmodule Demo.Base do\n  def base, do: ((\n"),
    });
    let Some(project) = project else { return };
    let engine = project.engine().await;
    for node in ["a", "b", "a"] {
        let id = id(node);
        let call = engine.call(&id, json!({ "name": "Ana" }));
        let out = tokio::time::timeout(Duration::from_secs(30), call).await;
        let error = out.expect("the worker waits without end").unwrap_err();
        assert!(error.to_string().contains("base.ex"), "{node}: {error}");
    }
}

/// A compiler counts the lines of the user's file, though the build adds a package or a namespace
/// to its copy (BLOK-669).
async fn a_mistake_is_on_its_own_line(lang: PolyLang, ext: &'static str, handler: &'static str) {
    let project = Project::new(Files {
        lang: Lang::Poly(lang),
        ext,
        handler,
        helper: ("unused.txt", ""),
        module: ("unused.txt", ""),
    });
    let Some(project) = project else { return };
    let path = project.path("a");
    let handler = PolyHandler {
        lang,
        node_id: id("a"),
        path: path.clone(),
        types: None,
    };
    let workers = prepare_poly_workers(&project.dir, &[handler]).await;
    let Some(Err(error)) = workers.get(&lang) else {
        panic!("{} built a broken handler", lang.slug());
    };
    let source = std::fs::read_to_string(&path).unwrap();
    let line = 1 + source.lines().position(|l| l.contains("missing")).unwrap();
    let at = if lang == PolyLang::CSharp {
        format!("{}({line},", path.display())
    } else {
        format!("{}:{line}:", path.display())
    };
    assert!(error.message.contains(&at), "{at} not in {error}");
}

#[tokio::test]
async fn java_names_the_line_of_a_mistake() {
    let source = "import java.util.Map;\n\nfinal class NODE {\n    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {\n        return missing;\n    }\n}\n";
    a_mistake_is_on_its_own_line(PolyLang::Java, "java", source).await;
}

#[tokio::test]
async fn kotlin_names_the_line_of_a_mistake() {
    let source = "import java.util.UUID\n\nfun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? =\n    missing\n";
    a_mistake_is_on_its_own_line(PolyLang::Kotlin, "kt", source).await;
}

#[tokio::test]
async fn csharp_names_the_line_of_a_mistake() {
    let source = "using System.Text.Json.Nodes;\n\npublic static class Handler\n{\n    public static object Execute(JsonObject input, JsonObject ctx) =>\n        missing;\n}\n";
    a_mistake_is_on_its_own_line(PolyLang::CSharp, "cs", source).await;
}
