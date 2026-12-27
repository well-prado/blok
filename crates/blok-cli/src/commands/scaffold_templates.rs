//! Language-specific starter handlers for `blokctl new node <domain/name@1> --runtime <lang>`.
//!
//! Every language runs on a persistent local worker that speaks the same NDJSON protocol and the
//! same `execute(input, ctx)` contract. Interpreted runtimes load the handler file directly;
//! compiled ones (Go, Rust, Swift, Java, Kotlin, C#, Dart) are built into `.blok/build/<lang>/`.

use blok_domain::{
    RUNTIME_BUN, RUNTIME_CSHARP, RUNTIME_DART, RUNTIME_ELIXIR, RUNTIME_GO, RUNTIME_JAVA,
    RUNTIME_KOTLIN, RUNTIME_NODEJS, RUNTIME_PHP, RUNTIME_PYTHON3, RUNTIME_RUBY, RUNTIME_RUST,
    RUNTIME_SWIFT,
};

/// Resolved file extension, starter source, and the host toolchain the worker needs.
#[derive(Debug)]
pub struct NodeTemplate {
    pub runtime_id: &'static str,
    pub ext: &'static str,
    pub source: String,
    /// Program that must be on PATH (overridable with `BLOK_<NAME>_BIN`).
    pub toolchain: &'static str,
    /// True when the worker is compiled ahead of time into `.blok/build/<lang>/`.
    pub compiled: bool,
}

const JS: &str = "// Node implementation for {ID} ({RT} persistent worker).
// Business errors: throw Object.assign(new Error(\"message\"), { code: \"declared_code\" });
export default async function execute(input, _ctx) {
  return { ok: true, echo: input };
}
";

const TS: &str = "// Node implementation for {ID} (Bun TypeScript persistent worker).
// Business errors: throw Object.assign(new Error(\"message\"), { code: \"declared_code\" });
export default async function execute(input: Record<string, unknown>, _ctx: unknown) {
  return { ok: true, echo: input };
}
";

const PY: &str = "# Node implementation for {ID} (Python 3 persistent worker).
# Business errors: raise an exception with a `code` attribute declared in the contract.
def execute(input, ctx):
    return {\"ok\": True, \"echo\": input}
";

const RUBY: &str = "# Node implementation for {ID} (Ruby persistent worker).
# Business errors: raise BlokError.new(\"declared_code\", \"message\")
def execute(input, ctx)
  { \"ok\" => true, \"echo\" => input }
end
";

const PHP: &str = "<?php
// Node implementation for {ID} (PHP persistent worker).
// Business errors: throw new BlokError('declared_code', 'message');
return function (array $input, array $ctx): array {
    return ['ok' => true, 'echo' => $input];
};
";

const ELIXIR: &str = "# Node implementation for {ID} (Elixir persistent worker).
# Business errors: raise Blok.Error, code: \"declared_code\", message: \"...\"
# Database (effects [\"db\"]): Blok.sql(ctx, \"SELECT ... $1\", [v])[\"rows\"]
# The module name must be unique across the project's Elixir handlers.
defmodule Nodes.{MOD} do
  def execute(input, _ctx), do: %{\"ok\" => true, \"echo\" => input}
end
";

const GO: &str =
    "// Node implementation for {ID} (Go persistent worker, built into .blok/build/go/).
// Standard library plus the worker's own `blok` package; the package clause is rewritten at build time.
// Another module: `blokctl deps add <node id> github.com/google/uuid@1.6.0` (uses.packages, locks/go/).
// Database (effects [\"db\"]): res, err := blok.Sql(ctx, \"SELECT ... $1\", v); res.Rows
// Business errors: return nil, blok.NewError(\"declared_code\", \"message\")
// Typed from the contract (BLOK-91): `func Execute(input Input, ctx map[string]any) (Output, error)`
// with Input, Output, ErrorCode constants and Fail(code, message) built beside this file
// (see .blok/types/go/ after `blokctl check`).
package handler

import \"blokworker/blok\"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
\t_ = blok.CtxOf(ctx) // StepKey, Attempt, StepStarts, Connections, Traceparent, Now
\treturn map[string]any{\"ok\": true, \"echo\": input}, nil
}
";

const RUST: &str =
    "// Node implementation for {ID} (Rust persistent worker, built into .blok/build/rust/).
// In scope without imports: `BlokError::new(code, message)` for declared business errors,
// `sql(text, json!([v]))` for the database (effects [\"db\"]), and `Ctx` (step_key, attempt, now, ...).
// A crate: `blokctl deps add <node id> uuid@1.11` (uses.packages, locks/rust/), then `uuid::Uuid`.
use serde_json::{Value, json};

pub fn execute(input: Value, _ctx: Ctx) -> Result<Value, BlokError> {
    Ok(json!({ \"ok\": true, \"echo\": input }))
}
";

const SWIFT: &str =
    "// Node implementation for {ID} (Swift persistent worker, built into .blok/build/swift/).
// Database (effects [\"db\"]): try sql(ctx, \"SELECT ... $1\", [v]).rows
// Business errors: throw BlokError(\"declared_code\", \"message\")
import Blok
import Foundation

// Typed from the contract (BLOK-91): `try Input.from(input)` and `try Output(..).toMap()` (see .blok/types/swift/).
func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    _ = Ctx(ctx) // stepKey, attempt, stepStarts, connections, traceparent, now
    return [\"ok\": true, \"echo\": input]
}
";

const JAVA: &str =
    "// Node implementation for {ID} (Java persistent worker, built into .blok/build/java/).
// Database (effects [\"db\"]): Blok.sql(ctx, \"SELECT ... $1\", v).rows()
// Business errors: throw new BlokError(\"declared_code\", \"message\");
import blok.Blok;
import blok.BlokError;
import java.util.Map;

final class {CLS} {
    // Typed from the contract (BLOK-91): `static Output execute(Input input, Map<String, Object> ctx)`,
    // with the Input and Output records and ErrorCode.X.fail(message) (see .blok/types/java/).
    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        Blok.ctx(ctx); // stepKey(), attempt(), stepStarts(), connections(), traceparent(), now()
        return Map.of(\"ok\", true, \"echo\", input);
    }
}
";

const KOTLIN: &str =
    "// Node implementation for {ID} (Kotlin persistent worker, built into .blok/build/kotlin/).
// Database (effects [\"db\"]): Blok.sql(ctx, \"SELECT ... \\$1\", v).rows()
// Business errors: throw BlokError(\"declared_code\", \"message\")
import blok.Blok
import blok.BlokError

// Typed from the contract (BLOK-91): `Input.from(input)` and `Output(..).toMap()` (see .blok/types/kotlin/).
fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    Blok.ctx(ctx) // stepKey(), attempt(), stepStarts(), connections(), traceparent(), now()
    return mapOf(\"ok\" to true, \"echo\" to input)
}
";

const CSHARP: &str =
    "// Node implementation for {ID} (C# persistent worker, built into .blok/build/csharp/).
// Do not declare a namespace: one is added per handler at build time.
// Database (effects [\"db\"]): Blok.Sql(\"SELECT ... $1\", v)[\"rows\"]
// Business errors: throw new BlokError(\"declared_code\", \"message\");
using System.Text.Json.Nodes;

public static class {CLS}
{
    // Typed from the contract (BLOK-91): `Input.From(input)`, and return an Output record (see .blok/types/csharp/).
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        _ = BlokCtx.Of(ctx); // StepKey, Attempt, StepStarts, Connections, Traceparent, Now
        return new Dictionary<string, object?> { [\"ok\"] = true, [\"echo\"] = input };
    }
}
";

const DART: &str =
    "// Node implementation for {ID} (Dart persistent worker, built into .blok/build/dart/).
// Database (effects [\"db\"]): (await sql(ctx, r'SELECT ... $1', [v])).rows
// Business errors: throw BlokError('declared_code', 'message');
import 'package:blok/blok.dart';

// Typed from the contract (BLOK-91): import '<path to>/.blok/types/dart/<node>/types.dart', then
// `Input.fromJson(input)` and `Output(..).toJson()`.
Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {
  Ctx(ctx); // stepKey, attempt, stepStarts, connections, traceparent, now
  return {'ok': true, 'echo': input};
}
";

/// The `demo/greet@1` starter that `blokctl init` writes, per language: (runtime, extension,
/// source). Each one answers `{ "greeting": "Hello, <name>!" }` for `{ "name": ... }`.
const GREET: [(&str, &str, &str); 13] = [
    (
        RUNTIME_NODEJS,
        "mjs",
        r"// Starter Node.js handler for demo/greet@1. Edit freely!
export default async function execute(input) {
  return { greeting: `Hello, ${input.name}!` };
}
",
    ),
    (
        RUNTIME_BUN,
        "ts",
        r"// Starter Bun TypeScript handler for demo/greet@1. Edit freely!
export default async function execute(input: { name: string }): Promise<{ greeting: string }> {
  return { greeting: `Hello, ${input.name}!` };
}
",
    ),
    (
        RUNTIME_PYTHON3,
        "py",
        r#"# Starter Python 3 handler for demo/greet@1. Edit freely!
def execute(input, ctx):
    return {"greeting": f"Hello, {input['name']}!"}
"#,
    ),
    (
        RUNTIME_RUBY,
        "rb",
        r#"# Starter Ruby handler for demo/greet@1. Edit freely!
def execute(input, ctx)
  { "greeting" => "Hello, #{input["name"]}!" }
end
"#,
    ),
    (
        RUNTIME_PHP,
        "php",
        r#"<?php
// Starter PHP handler for demo/greet@1. Edit freely!
return function (array $input, array $ctx): array {
    return ['greeting' => "Hello, {$input['name']}!"];
};
"#,
    ),
    (
        RUNTIME_ELIXIR,
        "ex",
        r#"# Starter Elixir handler for demo/greet@1. Edit freely!
defmodule Nodes.Demo.Greet do
  def execute(input, _ctx), do: %{"greeting" => "Hello, #{input["name"]}!"}
end
"#,
    ),
    (
        RUNTIME_GO,
        "go",
        r#"// Starter Go handler for demo/greet@1. Edit freely!
package greet

import "fmt"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	return map[string]any{"greeting": fmt.Sprintf("Hello, %v!", input["name"])}, nil
}
"#,
    ),
    (
        RUNTIME_RUST,
        "rs",
        r#"// Starter Rust handler for demo/greet@1. Edit freely!
use serde_json::{Value, json};

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    let name = input["name"].as_str().unwrap_or_default();
    Ok(json!({ "greeting": format!("Hello, {name}!") }))
}
"#,
    ),
    (
        RUNTIME_SWIFT,
        "swift",
        r#"// Starter Swift handler for demo/greet@1. Edit freely!
func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    ["greeting": "Hello, \(input["name"] as? String ?? "")!"]
}
"#,
    ),
    (
        RUNTIME_JAVA,
        "java",
        r#"// Starter Java handler for demo/greet@1. Edit freely!
import java.util.Map;

final class Greet {
    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        return Map.of("greeting", "Hello, " + input.get("name") + "!");
    }
}
"#,
    ),
    (
        RUNTIME_KOTLIN,
        "kt",
        r#"// Starter Kotlin handler for demo/greet@1. Edit freely!
fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? =
    mapOf("greeting" to "Hello, ${input["name"]}!")
"#,
    ),
    (
        RUNTIME_CSHARP,
        "cs",
        r#"// Starter C# handler for demo/greet@1. Edit freely!
using System.Text.Json.Nodes;

public static class Greet
{
    public static object Execute(JsonObject input, JsonObject ctx) =>
        new Dictionary<string, object?> { ["greeting"] = $"Hello, {input["name"]?.GetValue<string>()}!" };
}
"#,
    ),
    (
        RUNTIME_DART,
        "dart",
        r"// Starter Dart handler for demo/greet@1. Edit freely!
Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {
  return {'greeting': 'Hello, ${input['name']}!'};
}
",
    ),
];

/// Every language's `init` starter: (runtime id, extension, source).
pub const fn greet_starters() -> &'static [(&'static str, &'static str, &'static str)] {
    &GREET
}

/// The `init` starter for the first of `runtimes` (in the user's order) that runs local handlers:
/// (runtime id, extension, source). `None` when none of them does (e.g. only `runtime.wasi`).
pub fn greet_starter<'a>(
    runtimes: impl IntoIterator<Item = &'a str>,
) -> Option<(&'static str, &'static str, &'static str)> {
    runtimes
        .into_iter()
        .find_map(|rt| GREET.iter().copied().find(|(id, _, _)| *id == rt))
}

/// (runtime, extension, template, toolchain, compiled)
type Spec = (&'static str, &'static str, &'static str, &'static str, bool);

const SPECS: [Spec; 13] = [
    (RUNTIME_NODEJS, "mjs", JS, "node", false),
    (RUNTIME_BUN, "ts", TS, "bun", false),
    (RUNTIME_PYTHON3, "py", PY, "python3", false),
    (RUNTIME_RUBY, "rb", RUBY, "ruby", false),
    (RUNTIME_PHP, "php", PHP, "php", false),
    (RUNTIME_ELIXIR, "ex", ELIXIR, "elixir", false),
    (RUNTIME_GO, "go", GO, "go", true),
    (RUNTIME_RUST, "rs", RUST, "cargo", true),
    (RUNTIME_SWIFT, "swift", SWIFT, "swift", true),
    (RUNTIME_JAVA, "java", JAVA, "javac", true),
    (RUNTIME_KOTLIN, "kt", KOTLIN, "kotlinc", true),
    (RUNTIME_CSHARP, "cs", CSHARP, "dotnet", true),
    (RUNTIME_DART, "dart", DART, "dart", true),
];

/// Renders the starter handler for `canonical_rt`; unknown runtimes fall back to Node.js.
pub fn render_node_template(canonical_rt: &str, node_id: &str, stem: &str) -> NodeTemplate {
    let (runtime_id, ext, template, toolchain, compiled) = SPECS
        .iter()
        .copied()
        .find(|spec| spec.0 == canonical_rt)
        .unwrap_or(SPECS[0]);
    let domain = node_id.split('/').next().unwrap_or_default();
    let cls = pascal_case(stem);
    // One BEAM has one module of each name: `pay@2` beside `pay@1` needs its own.
    let major = node_id.rsplit('@').next().filter(|major| *major != "1");
    let version = major.map_or_else(String::new, |major| format!("V{major}"));
    let source = template
        .replace("{ID}", node_id)
        .replace("{RT}", runtime_id)
        .replace("{CLS}", &cls)
        .replace("{MOD}", &format!("{}.{cls}{version}", pascal_case(domain)));
    NodeTemplate {
        runtime_id,
        ext,
        source,
        toolchain,
        compiled,
    }
}

fn pascal_case(raw: &str) -> String {
    let joined: String = raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if joined.starts_with(|c: char| c.is_ascii_digit()) {
        format!("N{joined}")
    } else if joined.is_empty() {
        "Handler".to_owned()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greet_starter_follows_the_users_runtime_order_and_covers_every_language() {
        let pick = |rts: &[&str]| greet_starter(rts.iter().copied()).map(|(rt, ext, _)| (rt, ext));
        assert_eq!(
            pick(&["runtime.wasi", RUNTIME_GO, RUNTIME_PYTHON3]),
            Some((RUNTIME_GO, "go"))
        );
        assert_eq!(
            pick(&[RUNTIME_PYTHON3, RUNTIME_GO]),
            Some((RUNTIME_PYTHON3, "py"))
        );
        assert_eq!(pick(&["runtime.wasi"]), None);
        for spec in SPECS {
            let (_, ext, source) = greet_starter([spec.0]).unwrap();
            assert_eq!(ext, spec.1, "{} starter extension", spec.0);
            assert!(source.contains("Hello, "), "{} starter greets", spec.0);
        }
    }

    #[test]
    fn every_language_renders_its_own_extension_and_names() {
        let java = render_node_template(RUNTIME_JAVA, "billing/send-invoice@1", "send-invoice");
        assert_eq!(java.ext, "java");
        assert!(java.source.contains("final class SendInvoice"));
        assert!(java.compiled);
        let ex = render_node_template(RUNTIME_ELIXIR, "billing/send-invoice@1", "send-invoice");
        assert!(ex.source.contains("defmodule Nodes.Billing.SendInvoice do"));
        let next = render_node_template(RUNTIME_ELIXIR, "billing/send-invoice@2", "send-invoice");
        assert!(
            next.source
                .contains("defmodule Nodes.Billing.SendInvoiceV2 do")
        );
        let fallback = render_node_template("runtime.unknown", "a/b@1", "b");
        assert_eq!(fallback.runtime_id, RUNTIME_NODEJS);
        for spec in SPECS {
            let t = render_node_template(spec.0, "x/y@1", "y");
            assert!(!t.source.contains("{ID}") && !t.source.contains("{CLS}"));
            assert!(t.source.contains("x/y@1"), "{} names its node", spec.0);
        }
    }

    /// Every starter reaches the database through its worker's API, never by casting `ctx["sql"]`.
    #[test]
    fn no_starter_casts_ctx_sql() {
        for spec in SPECS {
            let t = render_node_template(spec.0, "x/y@1", "y");
            for cast in [
                "ctx[\"sql\"]",
                "ctx['sql']",
                "ctx.get(\"sql\")",
                "BiFunction",
                "NodeError",
            ] {
                assert!(!t.source.contains(cast), "{} starter uses {cast}", spec.0);
            }
        }
    }
}
