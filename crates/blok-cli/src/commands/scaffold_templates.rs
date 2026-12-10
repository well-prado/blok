//! Language-specific starter templates for `blokctl new node <domain/name@1> --runtime <lang>`
//! covering all Blok 3 local workers (`nodejs`, `bun`, `python3`) and all 10 Blok 2 gRPC sidecars.

use blok_domain::{
    RUNTIME_BUN, RUNTIME_CSHARP, RUNTIME_DART, RUNTIME_ELIXIR, RUNTIME_GO, RUNTIME_JAVA,
    RUNTIME_KOTLIN, RUNTIME_NODEJS, RUNTIME_PHP, RUNTIME_PYTHON3, RUNTIME_RUBY, RUNTIME_RUST,
    RUNTIME_SWIFT,
};

/// Resolved file extension, starter source, and optional sidecar port hint for a runtime.
#[derive(Debug)]
pub struct NodeTemplate {
    pub runtime_id: &'static str,
    pub ext: &'static str,
    pub source: String,
    pub sidecar_port: Option<u16>,
}

pub fn render_node_template(canonical_rt: &str, node_id: &str, stem: &str) -> NodeTemplate {
    if let Some(sidecar) = render_compiled_sidecar(canonical_rt, node_id, stem) {
        return sidecar;
    }
    if let Some(sidecar) = render_scripting_sidecar(canonical_rt, node_id, stem) {
        return sidecar;
    }
    match canonical_rt {
        RUNTIME_BUN => tpl(
            RUNTIME_BUN,
            "ts",
            None,
            format!(
                "// Node implementation for {node_id} (Bun TypeScript persistent worker)\n\
                 export default async function execute(input: Record<string, unknown>, _ctx: unknown) {{\n\
                 \x20 return {{ ok: true, echo: input }};\n\
                 }}\n"
            ),
        ),
        RUNTIME_PYTHON3 => tpl(
            RUNTIME_PYTHON3,
            "py",
            None,
            format!(
                "# Node implementation for {node_id} (Python 3 persistent worker)\n\
                 def execute(input, ctx):\n\
                 \x20   return {{\"ok\": True, \"echo\": input}}\n"
            ),
        ),
        _ => tpl(
            RUNTIME_NODEJS,
            "mjs",
            None,
            format!(
                "// Node implementation for {node_id} ({RUNTIME_NODEJS} persistent worker)\n\
                 export default async function execute(input, _ctx) {{\n\
                 \x20 return {{ ok: true, echo: input }};\n\
                 }}\n"
            ),
        ),
    }
}

fn render_compiled_sidecar(canonical_rt: &str, node_id: &str, stem: &str) -> Option<NodeTemplate> {
    let cls = pascal_case(stem);
    Some(match canonical_rt {
        RUNTIME_GO => tpl(
            RUNTIME_GO,
            "go",
            Some(9001),
            format!(
                "// gRPC sidecar node {node_id} (sdks/go — register with your Go sidecar on port 9001)\n\
                 package nodes\n\n\
                 func Execute(input map[string]any) (map[string]any, error) {{\n\
                 \x20\treturn map[string]any{{\"ok\": true, \"echo\": input}}, nil\n\
                 }}\n"
            ),
        ),
        RUNTIME_RUST => tpl(
            RUNTIME_RUST,
            "rs",
            Some(9002),
            format!(
                "// gRPC sidecar node {node_id} (sdks/rust — port 9002)\n\
                 use serde_json::{{Value, json}};\n\n\
                 pub fn execute(input: Value) -> Value {{\n\
                 \x20   json!({{ \"ok\": true, \"echo\": input }})\n\
                 }}\n"
            ),
        ),
        RUNTIME_JAVA => tpl(
            RUNTIME_JAVA,
            "java",
            Some(9003),
            format!(
                "// gRPC sidecar node {node_id} (sdks/java — port 9003)\n\
                 import java.util.Map;\n\n\
                 public final class {cls}Node {{\n\
                 \x20 public static Map<String, Object> execute(Map<String, Object> input) {{\n\
                 \x20   return Map.of(\"ok\", true, \"echo\", input);\n\
                 \x20 }}\n\
                 }}\n"
            ),
        ),
        RUNTIME_KOTLIN => tpl(
            RUNTIME_KOTLIN,
            "kt",
            Some(9011),
            format!(
                "// gRPC sidecar node {node_id} (sdks/kotlin — port 9011)\n\
                 fun execute(input: Map<String, Any?>): Map<String, Any?> =\n\
                 \x20   mapOf(\"ok\" to true, \"echo\" to input)\n"
            ),
        ),
        RUNTIME_CSHARP => tpl(
            RUNTIME_CSHARP,
            "cs",
            Some(9004),
            format!(
                "// gRPC sidecar node {node_id} (sdks/csharp — port 9004)\n\
                 using System.Collections.Generic;\n\n\
                 public static class {cls}Node {{\n\
                 \x20 public static Dictionary<string, object?> Execute(Dictionary<string, object?> input) =>\n\
                 \x20   new() {{ [\"ok\"] = true, [\"echo\"] = input }};\n\
                 }}\n"
            ),
        ),
        _ => return None,
    })
}

fn render_scripting_sidecar(canonical_rt: &str, node_id: &str, stem: &str) -> Option<NodeTemplate> {
    let cls = pascal_case(stem);
    Some(match canonical_rt {
        RUNTIME_PHP => tpl(
            RUNTIME_PHP,
            "php",
            Some(9005),
            format!(
                "<?php\n// gRPC sidecar node {node_id} (sdks/php — port 9005)\n\
                 return function (array $input): array {{\n\
                 \x20   return ['ok' => true, 'echo' => $input];\n\
                 }};\n"
            ),
        ),
        RUNTIME_RUBY => tpl(
            RUNTIME_RUBY,
            "rb",
            Some(9006),
            format!(
                "# gRPC sidecar node {node_id} (sdks/ruby — port 9006)\n\
                 def execute(input, _ctx)\n\
                 \x20 {{ ok: true, echo: input }}\n\
                 end\n"
            ),
        ),
        RUNTIME_ELIXIR => tpl(
            RUNTIME_ELIXIR,
            "ex",
            Some(10010),
            format!(
                "# gRPC sidecar node {node_id} (sdks/elixir — port 10010)\n\
                 defmodule BlokNode.{cls} do\n\
                 \x20 def execute(input, _ctx), do: %{{ok: true, echo: input}}\n\
                 end\n"
            ),
        ),
        RUNTIME_SWIFT => tpl(
            RUNTIME_SWIFT,
            "swift",
            Some(9008),
            format!(
                "// gRPC sidecar node {node_id} (sdks/swift — port 9008)\n\
                 func execute(_ input: [String: Any]) -> [String: Any] {{\n\
                 \x20 return [\"ok\": true, \"echo\": input]\n\
                 }}\n"
            ),
        ),
        RUNTIME_DART => tpl(
            RUNTIME_DART,
            "dart",
            Some(9009),
            format!(
                "// gRPC sidecar node {node_id} (sdks/dart — port 9009)\n\
                 Map<String, dynamic> execute(Map<String, dynamic> input) {{\n\
                 \x20 return {{'ok': true, 'echo': input}};\n\
                 }}\n"
            ),
        ),
        _ => return None,
    })
}

fn tpl(
    runtime_id: &'static str,
    ext: &'static str,
    sidecar_port: Option<u16>,
    source: String,
) -> NodeTemplate {
    NodeTemplate {
        runtime_id,
        ext,
        source,
        sidecar_port,
    }
}

fn pascal_case(raw: &str) -> String {
    raw.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect()
}
