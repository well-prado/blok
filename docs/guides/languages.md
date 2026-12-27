# Writing nodes in 13 languages

A node's handler can be written in Node.js, Bun (TypeScript), Python, Ruby, PHP,
Elixir, Go, Rust, Swift, Java, Kotlin, C# or Dart. Whatever the language, the
node is the same thing: a JSON contract (`<name>.contract.json`), one handler
file beside it, and a test file (`<name>.test.json`). Workflows call a Go node
and a Python node the same way, and you can mix languages in one app.

Each language runs in a **persistent worker**: a small pool of long-lived
processes per language, started once and reused for every step, never a process
per call. Compiled languages are built once into `.blok/build/<lang>/` and
rebuilt only when a handler, a file beside it or a module it uses changes.

## The languages

| `--runtime` | File | Entry point | Business error | Needs on your machine |
|---|---|---|---|---|
| `nodejs` | `.mjs` | `export default async function execute(input, ctx)` | `throw Object.assign(new Error(msg), { code })` | `node` |
| `bun` | `.ts` | same as Node.js, typed with `Handler<"id@1">` from `.blok/node.d.ts` | same as Node.js | `bun` |
| `python3` | `.py` | `def execute(input, ctx)` | an exception with a `code` attribute | `python3` |
| `ruby` | `.rb` | `def execute(input, ctx)` | `raise BlokError.new("code", "msg")` | `ruby` 3.2+ |
| `php` | `.php` | `return function (array $input, array $ctx): array { ... };` | `throw new BlokError('code', 'msg')` | `php` |
| `elixir` | `.ex` | a module with `def execute(input, ctx)` | `raise Blok.Error, code: "code", message: "msg"` | `elixir` |
| `go` | `.go` | `func Execute(input, ctx map[string]any) (any, error)` | `blok.NewError("code", "msg")` | `go` |
| `rust` | `.rs` | `pub fn execute(input: Value, ctx: Ctx) -> Result<Value, BlokError>` | `BlokError::new("code", "msg")` | `cargo` |
| `swift` | `.swift` | `func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any` | `BlokError("code", "msg")` | `swift` |
| `java` | `.java` | a class with `static Object execute(Map<String, Object>, Map<String, Object>)` | `new BlokError("code", "msg")` | `javac` (JDK 21) |
| `kotlin` | `.kt` | top-level `fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any?` | `BlokError("code", "msg")` | `kotlinc` |
| `csharp` | `.cs` | a class with `static object Execute(JsonObject input, JsonObject ctx)` | `new BlokError("code", "msg")` | `dotnet` |
| `dart` | `.dart` | top-level `execute(Map<String, dynamic>, Map<String, dynamic>)` | `BlokError('code', 'msg')` | `dart` |

The full contract of each language, including typed handlers generated from the
node's contract (`.blok/types/<lang>/`) and how each one reaches the database, is
in [ADR 0019](../architecture/adr-0019-polyglot-local-workers.md) and
[ADR 0020](../architecture/adr-0020-block-sql-on-host-database.md).

## Commands

```bash
blokctl new node <domain>/<name>@1 --runtime <lang>   # contract + starter handler + test; enables the runtime in blok.json
blokctl test <domain>/<name>@1                        # runs the node's test file in its own worker
blokctl run <domain>/<name>@1 --input '{"..": ".."}'  # calls the node once
blokctl build                                         # compiles every compiled-language worker ahead of time
blokctl runtime list                                  # which toolchains this machine has
```

## Example: one node per language

```bash guide-test
blokctl init poly --runtimes runtime.nodejs
cd poly
blokctl runtime list
```

Each language below gets a starter node and runs its test. A step whose
toolchain is not installed is skipped when this guide runs in CI, so install only
the languages you use.

```bash guide-test
blokctl new node demo/hi-nodejs@1 --runtime nodejs
blokctl test demo/hi-nodejs@1
```

```bash guide-test requires=bun
blokctl new node demo/hi-bun@1 --runtime bun
blokctl test demo/hi-bun@1
```

```bash guide-test requires=python3
blokctl new node demo/hi-python3@1 --runtime python3
blokctl test demo/hi-python3@1
```

```bash guide-test requires=ruby
blokctl new node demo/hi-ruby@1 --runtime ruby
blokctl test demo/hi-ruby@1
```

```bash guide-test requires=php
blokctl new node demo/hi-php@1 --runtime php
blokctl test demo/hi-php@1
```

```bash guide-test requires=elixir
blokctl new node demo/hi-elixir@1 --runtime elixir
blokctl test demo/hi-elixir@1
```

```bash guide-test requires=go
blokctl new node demo/hi-go@1 --runtime go
blokctl test demo/hi-go@1
```

```bash guide-test requires=cargo
blokctl new node demo/hi-rust@1 --runtime rust
blokctl test demo/hi-rust@1
```

```bash guide-test requires=swift
blokctl new node demo/hi-swift@1 --runtime swift
blokctl test demo/hi-swift@1
```

```bash guide-test requires=javac
blokctl new node demo/hi-java@1 --runtime java
blokctl test demo/hi-java@1
```

```bash guide-test requires=kotlinc
blokctl new node demo/hi-kotlin@1 --runtime kotlin
blokctl test demo/hi-kotlin@1
```

```bash guide-test requires=dotnet
blokctl new node demo/hi-csharp@1 --runtime csharp
blokctl test demo/hi-csharp@1
```

```bash guide-test requires=dart
blokctl new node demo/hi-dart@1 --runtime dart
blokctl test demo/hi-dart@1
```

Then build every compiled worker ahead of time, check the project and call a
node directly:

```bash guide-test
blokctl build
blokctl check
blokctl run demo/hi-nodejs@1 --input '{"hello": "blok"}' | grep '"hello": "blok"'
```

## Example: a business error, in Node.js and Go

A node fails on purpose with a code its contract declares in `"errors"`; a
workflow maps the code to an HTTP status, and a test case expects it. Here is
the same node, `greet/name`, in two languages.

```bash guide-test
blokctl new node greet/name@1 --runtime nodejs
```

```json file=nodes/v1/name/name.contract.json
{
  "id": "greet/name@1",
  "description": "Greets a person by name; refuses an empty name.",
  "input": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
  "output": {
    "type": "object",
    "properties": { "greeting": { "type": "string" } },
    "required": ["greeting"],
    "additionalProperties": false
  },
  "errors": ["empty_name"],
  "effects": [],
  "reuse": { "checked": ["text/template@1"], "why": "A teaching example of a business error in each language." }
}
```

```js file=nodes/v1/name/name.mjs
export default async function execute(input) {
  const name = input.name.trim();
  if (name === "") {
    throw Object.assign(new Error("a name is required"), { code: "empty_name" });
  }
  return { greeting: `Hello, ${name}!` };
}
```

```json file=nodes/v1/name/name.test.json
{
  "node": "greet/name@1",
  "cases": [
    { "name": "greets", "input": { "name": " Ana " }, "expect": { "output": { "greeting": "Hello, Ana!" } } },
    { "name": "refuses an empty name", "input": { "name": "  " }, "expect": { "error": "empty_name" } }
  ]
}
```

```bash guide-test
blokctl test greet/name@1
```

The same node in Go: delete the `.mjs` handler and put a `.go` one beside the
same contract and test. The test file does not change, and it passes as before.

```bash guide-test requires=go
rm nodes/v1/name/name.mjs
```

```go file=nodes/v1/name/name.go requires=go
package handler

import (
	"strings"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	name, _ := input["name"].(string)
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, blok.NewError("empty_name", "a name is required")
	}
	return map[string]any{"greeting": "Hello, " + name + "!"}, nil
}
```

```bash guide-test requires=go
blokctl test greet/name@1
```

## The database and a connection, in each language

A node that declares `"effects": ["db"]` runs SQL on the project's database, and
one that lists `"connections": { "psp": {} }` reads that connection's fields.
Here is the number of orders of a customer, and the field `apiKey` of `psp`:

| Language | Rows of the database | A connection's field |
|---|---|---|
| Node.js, Bun | `const { rows } = await ctx.sql("SELECT .. $1", [id])` | `ctx.connections.psp.apiKey` |
| Python | `ctx["sql"]("SELECT .. $1", [id])["rows"]` | `ctx["connections"]["psp"]["apiKey"]` |
| Ruby | `ctx["sql"].call("SELECT .. $1", [id])["rows"]` | `ctx["connections"]["psp"]["apiKey"]` |
| PHP | `$ctx['sql']('SELECT .. $1', [$id])['rows']` | `$ctx['connections']['psp']['apiKey']` |
| Elixir | `Blok.sql(ctx, "SELECT .. $1", [id])["rows"]` | `ctx["connections"]["psp"]["apiKey"]` |
| Go | `res, err := blok.Sql(ctx, "SELECT .. $1", id)`, then `res.Rows` | `blok.CtxOf(ctx).Connections["psp"]["apiKey"]` |
| Rust | `sql_rows::<Order>("SELECT .. $1", json!([id]))?` | `ctx.connections["psp"]["apiKey"]` |
| Swift | `try sql(ctx, "SELECT .. $1", [id]).rows` | `Ctx(ctx).connections["psp"]?["apiKey"]` |
| Java, Kotlin | `Blok.sql(ctx, "SELECT .. $1", id).rows()` | `Blok.ctx(ctx).connections().get("psp").get("apiKey")` |
| C# | `Blok.Sql("SELECT .. $1", id)["rows"]` | `ctx["connections"]!["psp"]!["apiKey"]` |
| Dart | `(await sql(ctx, r'SELECT .. $1', [id])).rows` | `Ctx(ctx).connections['psp']?['apiKey']` |

In Kotlin and Dart a `$` inside a text starts a variable: write `\$1` in Kotlin
and a raw text, `r'..'`, in Dart.

**Whole numbers.** JavaScript rounds a whole number past 2^53
(9,007,199,254,740,992); every other language keeps it. In Go a number of
`input`, `ctx` or a row is a `float64`, and an `int64` only past 2^53:
`cents, ok := blok.Int(input["cents"])` reads both.

## The key-value store, in each language

A node that declares `"effects": ["kv"]` (`["kv.read"]` when it only reads) keeps
values, counters and flags between requests, on every replica. Here it counts a
visit in a window of one minute, and reads a value:

| Language | Count, for one minute | Read |
|---|---|---|
| Node.js, Bun | `await ctx.kv.incr("hits", 1, { ttlMs: 60000 })` | `await ctx.kv.get("plan")` |
| Python | `ctx["kv"].incr("hits", 1, ttl_ms=60000)` | `ctx["kv"].get("plan")` |
| Ruby | `ctx["kv"].incr("hits", 1, ttl_ms: 60_000)` | `ctx["kv"].get("plan")` |
| PHP | `$ctx['kv']->incr('hits', 1, ttlMs: 60000)` | `$ctx['kv']->get('plan')` |
| Elixir | `Blok.Kv.incr(ctx, "hits", 1, ttl_ms: 60_000)` | `Blok.Kv.get(ctx, "plan")` |
| Go | `n, err := blok.Kv(ctx).Incr("hits", 1, 60_000)` | `plan, err := blok.Kv(ctx).Get("plan")` |
| Rust | `kv().incr_for("hits", 1, 60_000)?` | `kv().get("plan")?` |
| Swift | `try Kv(ctx).incr("hits", 1, ttlMs: 60_000)` | `try Kv(ctx).get("plan")` |
| Java, Kotlin | `Blok.kv(ctx).incr("hits", 1, 60_000)` | `Blok.kv(ctx).get("plan")` |
| C# | `Blok.Kv.Incr("hits", 1, ttlMs: 60_000)` | `Blok.Kv.Get("plan")` |
| Dart | `await Kv(ctx).incr('hits', ttlMs: 60000)` | `await Kv(ctx).get('plan')` |

Each has `set` (key, value and the same optional time to live), `delete` (`del` in
JavaScript) and `publish` (channel, payload) too. A key that is absent or expired
reads as the language's null. A value is any JSON up to 64 KiB, and a refused call
is a business error with the code `kv_invalid`, `kv_not_a_number`,
`kv_unavailable` or `capability_denied` (the contract has no `kv` effect;
`blokctl check` says so first).

## More than one file in a node

Put the other files beside the handler, in the node's folder. They belong to that
node alone: two nodes may each have a `helper` with the same names in it.

| Language | How the handler uses `helper` beside it |
|---|---|
| Node.js, Bun | `import { rate } from "./helper.mjs"` |
| Python | `from helper import rate` or `from .helper import rate` |
| Ruby | `require_relative "helper"` |
| Go, Java, Kotlin, Swift, C# | nothing to write: every file of the language in the folder is compiled with the handler, in its package or namespace |
| Rust | `#[path = "helper.rs"] mod helper;` |
| Dart | `import 'helper.dart';` |
| PHP | `require_once __DIR__ . '/helper.php';`, with a `namespace` of the node's own at the top of both files |
| Elixir | `Code.require_file("helper.ex", __DIR__)`, with the module named after the node |

PHP and Elixir have one table of names for the whole worker, so two files that
declare the same function, class or module cannot both load. `blokctl check`
names the two files, and the second one answers `invalid_handler`. In a PHP file
with a `namespace`, write `\BlokError`.

A file whose name ends in `_test`, `.test`, `Test` or `Tests` is left out of the
build. Code that several nodes share is a
[module](../architecture/node-isolation.md): a folder in `lib/` with a
`module.json`, listed in each contract's `"uses": { "modules": [..] }`. Go, Java,
Kotlin, Swift and C# then compile its files with each handler that lists it; the
others import it by its path (Python: `from ....lib.rates.rates import rate`, one
dot more than the folders to go up).

The greeting above, with its text in a second Go file:

```go file=nodes/v1/name/text.go requires=go
package handler

func hello(name string) string { return "Hello, " + name + "!" }
```

```go file=nodes/v1/name/name.go requires=go
package handler

import (
	"strings"

	"blokworker/blok"
)

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	name, _ := input["name"].(string)
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, blok.NewError("empty_name", "a name is required")
	}
	return map[string]any{"greeting": hello(name)}, nil
}
```

```bash guide-test requires=go
blokctl test greet/name@1
```

## Pitfalls

- **Concurrency differs by language.** Node.js, Bun, Rust, Go, Java, Kotlin, C#
  and Elixir workers take many requests at once, so module-level state in those
  handlers is shared between requests and must be safe to share. Python, Ruby,
  PHP, Swift and Dart take one request per process.
- **Log with `ctx.log`, measure with `ctx.metrics`**: every language has both, and each line carries its run. The forms are in the
  [observability guide](observability.md#log-and-measure-from-a-node).
- **Standard library only, unless declared.** A handler imports its own folder
  and what the contract lists in `"uses"`; Go and Rust packages go through
  `blokctl deps add` and a lock in `locks/<lang>/`
  ([ADR 0042](../architecture/adr-0042-third-party-packages-per-language.md)).
- **Never read secrets from the environment.** Every language gets them in
  `ctx.connections` (or its typed equivalent).
- **`serve` refuses to boot when a language cannot run**, naming it. Prebuild with
  `blokctl build`, or use the `deploy init` Dockerfile, which compiles each
  language in its own stage (see the [deploy guide](deploy.md)).
- **One request per process languages need more processes** for the same load;
  put CPU-heavy work there behind a queue.

## Reference

- [ADR 0019: polyglot local workers](../architecture/adr-0019-polyglot-local-workers.md),
  [ADR 0025: one worker, many requests](../architecture/adr-0025-one-worker-many-requests.md),
  [ADR 0024: one tree per crossing (Rust types)](../architecture/adr-0024-one-tree-per-crossing.md),
  [ADR 0042: third-party packages](../architecture/adr-0042-third-party-packages-per-language.md),
  [ADR 0016: JavaScript runtimes](../history/architecture/adr-0016-javascript-runtimes.md),
  [ADR 0017: Elixir](../history/architecture/adr-0017-elixir-beam-runtime.md),
  [node isolation](../architecture/node-isolation.md)
- [contract reference](../reference/contract.md), [node test files](../reference/node-test.md),
  [CLI reference](../reference/cli.md), [versioning](../releases/versioning.md)
