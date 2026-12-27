# ADR 0019: Polyglot local workers

- Status: Accepted
- Date: 2026-12-11
- Scope: Blok 3 Rust core (`blok-triggers`, `blok-cli`)

## Context

Blok 3 ran project node handlers locally only for Node.js, Bun and Python 3
(`PersistentLocalWorker`, NDJSON over stdio). The other ten languages were
reachable only as gRPC sidecars that the developer had to write, start and
wire with `blokctl runtime add <lang> --endpoint ...`. A node scaffolded with
`blokctl new node --runtime go` therefore answered `501 not_implemented` until
a sidecar existed. "Any application in any language" required a sidecar
project per language.

## Decision

Every language runs project handlers on a persistent local worker that speaks
the same protocol as the JS/Python workers. gRPC sidecars stay, for remote or
separately deployed services.

### Protocol (all languages)

- Request, one line on stdin:
  `{"ctx": {"attempt", "connections", "nodeId", "now", "runId", "stepKey", "stepStarts", "traceparent"}, "id": n, "input": {...}, "module": "<absolute handler path>"}`.
  `stepKey` is `<runId>:<step path>`, the same on every retry and replay of that step in its run (null
  outside a run's step); `attempt` is 1 on the first try and higher on each retry, of the step or of
  its run (a queue job delivered again after a crash included). `stepStarts` counts the starts of
  this step only, in its run and this one included: a step first reached on a retried run sees 1,
  and a start that may have reached the outside world (a crash or timeout after it began) makes
  every later one 2 or more. A start that ended with an error the contract lists in
  `"nothingDone"` is not counted (ADR 0022, BLOK-259), nor is one the host stopped before it called the
  handler (a spent budget, BLOK-261). A handler may say on a retryable error how long the service asked to
  wait: the worker sends it in the error frame (`"retryAfterMs"`), and the run does not try again
  before it (BLOK-262, BLOK-266). JavaScript sets `err.retryAfterMs`, Python `err.retry_after_ms`,
  Ruby `BlokError.new(code, msg, retry_after_ms: 7000)`, PHP `new BlokError($code, $msg,
  retryAfterMs: 7000)`, Elixir `raise Blok.Error, code: .., message: .., retry_after_ms: 7000`, Go
  `blok.NewRetryError(code, msg, 7000)` (or an error with `RetryAfterMs() int64`), Rust
  `BlokError::new(code, msg).retry_after_ms(7000)`, Java, Kotlin and C# `BlokError(code, msg, 7000)`
  (or an exception with `getRetryAfterMs()`, `val retryAfterMs`, a `RetryAfterMs` property), Dart
  and Swift `BlokError(code, msg, retryAfterMs: 7000)` (or an error with that field). A handler may
  also say what it knows of any error (`"details"` in the frame), an object of up to 64 KiB that `onError`,
  `catch` and `errorBody` read; any other value is left out (BLOK-394, BLOK-395). JavaScript and Python
  set `err.details`, Ruby, PHP, Elixir, Dart and Swift take `details:` in the error above, Go
  `blok.WithDetails(err, map)`, Rust `.details(json!({..}))`, Java and Kotlin `.details(map)`, C#
  `new BlokError(code, msg) { Details = .. }` (or an error with that method, field or property). A handler passes `stepKey` to an outside service as the idempotency
  key of an effect, and sends an effect whose receiver takes no such key only when `stepStarts` is
  1. The engine reads the count from the run's `started` events only once the run is past its
  first generation, so a first run pays no read for it. `now` is the time in unix ms: the instant a
  test file's `"now"` fixes under `blokctl test`, the host clock otherwise. A handler reads it
  instead of its language's clock, so a test of an expiry or a TOTP code answers the same every day.
  A worker that writes the request's `id` in its frames takes many requests at
  once (Node.js and Bun; Rust while its requests wait on `ctx.sql`); the others
  take one at a time (ADR 0025).
- Response frame on stdout: `\x1e` + `{"ok": true, "output": ...}` or
  `{"ok": false, "code": "...", "message": "..."}` + `\n`.
- The leading ASCII record separator marks a frame. Every other stdout byte is
  user output and is forwarded to stderr, so a stray `print`, `fmt.Println` or
  native library writing to fd 1 can never corrupt the stream.
- A worker whose process ends or breaks the protocol fails each request on it
  with `worker_lost` (Dependency, retryable, 503 with `Retry-After: 1`; the
  message carries the pid and exit status or signal) and, if it died under
  requests, is replaced at once. An idempotent node retries it in-process like
  `timeout`; a durable run retries the step. A worker holding an abandoned
  request (step timeout, client gone) takes no new request until that request
  answers: the next one goes to another worker, started at once if needed
  (BLOK-183). If it has not answered within 2 s, the worker is killed with
  SIGKILL. A worker that takes many requests at once is pinged first (the probe
  under a fresh id): one that still answers (a Go goroutine or a Java thread
  looping, a slow call) is killed once its other requests are done instead. On
  a worker that runs one request per thread (Rust, ADR 0025) it is killed even
  if other requests answered meanwhile. Every worker dies with its host, even
  a host killed with SIGKILL: on Linux it is started with
  `PR_SET_PDEATHSIG = SIGKILL`, by a thread that lives as long as the process
  (Linux sends it when the *thread* that started the worker ends, and the
  async runtime's threads may end: BLOK-391); elsewhere it exits when its stdin closes, which
  a worker stuck in a handler never reads (BLOK-182). The Node/Bun bootstrap exits on an
  uncaught exception or unhandled rejection. A worker gets 60 s to answer its
  boot probe.
- A line is at most 16 MiB either way (BLOK-184). A request line over it is
  never sent: the step fails with `input_too_large`. A frame over it is skipped
  up to its newline and its request fails with `output_too_large` (a call frame
  is answered with that code too, so its handler ends); the worker keeps serving.
  Both are Internal errors and not retryable (the same step writes the same
  line again), with `details: {bytes, limitBytes}` and a remediation: write the
  data to storage and pass a reference. The host finds the request in the
  frame's top-level `"id"`, which every bootstrap writes before the output; a
  frame that names none while two or more requests are in flight retires the
  worker with `worker_lost`. A user line over 16 MiB with no marker is forwarded
  to stderr in pieces.
- A line is at most 16 MiB either way (BLOK-184). A request line over it is
  never sent: the step fails with `input_too_large`. A frame over it is skipped
  up to its newline and its request fails with `output_too_large` (a call frame
  is answered with that code too, so its handler ends); the worker keeps serving.
  Both are Internal errors and not retryable (the same step writes the same
  line again), with `details: {bytes, limitBytes}` and a remediation: write the
  data to storage and pass a reference. The host finds the request in the
  frame's top-level `"id"`, which every bootstrap writes before the output; a
  frame that names none while two or more requests are in flight retires the
  worker with `worker_lost`. A user line over 16 MiB with no marker is forwarded
  to stderr in pieces.
- A request for an unknown module answers an `invalid_handler` frame; the pool
  uses this as its readiness probe, with `"id": 0`.

**Being told to stop (BLOK-463).** A worker that takes many requests at once reads `{"id": n, "stop": true}` while its handlers run: request `n`
need not go on, since its run was asked to stop or nobody waits for the answer. JavaScript gives it as `ctx.signal`, Go as `blok.Context(ctx)`, C# as
`Blok.Stopping`, Java and Kotlin as `Blok.stopped(ctx)`, Elixir as `Blok.stopped?(ctx)`. A worker that reads stdin only when a handler calls the host has a call for it,
`{"call": "stopped"}`, answered with `{"ok": true, "value": true|false}`: Python `ctx["stopped"]()`, Ruby `ctx["stopped"].call`, PHP `$ctx['stopped']()`, Rust `stopped()`, Swift
`stopped(ctx)`, Dart `await stopped(ctx)`. A refused call counts as a yes. `polyglot_stop.rs` tests the 13 languages.

### Handler contract per language

The handler sits next to its contract (`nodes/v1/<node>/<node>.<ext>`) and is
found by extension.

| Language | File | Entry point | Business error |
|---|---|---|---|
| Ruby | `.rb` | `def execute(input, ctx)` | `raise BlokError.new("code", "msg")` |
| PHP | `.php` | `return function (array $input, array $ctx) { ... };` | `throw new BlokError('code', 'msg')` |
| Elixir | `.ex` / `.exs` | module with `def execute(input, ctx)` | `raise Blok.Error, code: "code", message: "msg"` |
| Go | `.go` | `func Execute(input, ctx map[string]any) (any, error)` | `blok.NewError("code", "msg")` (`import "blokworker/blok"`), or any error with `Code() string` |
| Rust | `.rs` | `pub fn execute(input: Value, ctx: Value) -> Result<Value, NodeError>`, or any serde types for input and output (ADR 0024) and `ctx: Ctx` | `BlokError::new("code", "msg")` (`NodeError` is the same type) |
| Swift | `.swift` | `func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any` | `BlokError("code", "msg")` (`import Blok`), or an `Error` with `code: String` |
| Java | `.java` | a class with `static Object execute(Map<String, Object>, Map<String, Object>)` | `new BlokError("code", "msg")` (`import blok.BlokError;`), or an exception with `getCode()` |
| Kotlin | `.kt` | top-level `fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any?` | `BlokError("code", "msg")` (`import blok.BlokError`), or an exception with `val code` |
| C# | `.cs` | a class with `static object Execute(JsonObject input, JsonObject ctx)` | `new BlokError("code", "msg")`, or an exception with a `Code` property |
| Dart | `.dart` | top-level `execute(Map<String, dynamic>, Map<String, dynamic>)` | `BlokError('code', 'msg')` (`import 'package:blok/blok.dart';`), or an exception with a `code` field |

`blokctl new node <id> --runtime <lang>` writes these starters and records the
runtime in `blok.json`. Each compiled worker carries its own small API, generated with it (no package
to install): `Sql` on the project database (ADR 0020), the shared `BlokError`, and the request's ctx
typed (`stepKey`, `attempt`, `stepStarts`, `connections`, `traceparent`, `now`): Go `blok.CtxOf(ctx)`,
Java/Kotlin `Blok.ctx(ctx)`, C# `BlokCtx.Of(ctx)`, Swift and Dart `Ctx(ctx)`, Rust `ctx: Ctx`.

### Types from the contract (BLOK-91)

Every handler can be typed by its contract, from the same schema walk as
`.blok/node.d.ts` (`blok_domain::Shape`), with one small emitter per language
(`crates/blok-triggers/src/polyglot/types/`). A compiled worker's build writes
them beside each handler, in its package, so a handler that reads a field its
contract does not have fails the build (`blokctl build`, `dev` and the
`deploy init` image stages alike) with the compiler's message on the user's
file. `blokctl check` and `new node` also write them to
`.blok/types/<lang>/<domain>/<name>_v<major>/` for the editor.

| Language | Generated | Handler |
|---|---|---|
| Go | a struct per object (`json` tags), `ErrorCode` constants, `Fail(code, msg)`, `DecodeInput`, `DecodeConnections` | `func Execute(input Input, ctx map[string]any) (Output, error)`, or the map signature |
| Java | a record per object with `from(map)`/`toMap()`, `Connections.from(ctx.get("connections"))`, `ErrorCode.X.fail(msg)` | `static Output execute(Input input, Map<String, Object> ctx)`, or the map signature |
| Kotlin | a data class per object with `from(map)`/`toMap()` | map signature; `Input.from(input)`, `Output(..).toMap()` |
| C# | a record per object (System.Text.Json names), `From(node)`, `ErrorCode` constants, `NodeFailure` | `JsonObject` signature; `Input.From(input)`, return a record |
| Swift | a `Codable` struct per object with `from(_:)`/`toMap()` | map signature; `try Input.from(input)` |
| Dart | a class per object with `fromJson`/`toJson`, in `.blok/types/dart/<node>/types.dart` | imports that file by its relative path; `Input.fromJson(input)` |
| PHP / Ruby / Elixir | PHPStan array shapes, RBS, typespecs with a field list | for the checker only; the worker does not read them |

Go and Java pick the signature at build time: Go's entry is one generic
adapter over `func(I, C) (O, error)` (a map input passes through, anything
else is decoded from JSON); Java's is two overloads over the handler's
`execute` method reference, so exactly one applies. Kotlin, C#, Swift and Dart
keep the map signature in this slice and decode with the generated helper.
A handler whose own source declares one of the generated names (an older
handler with its own `Input`) builds without them. Rust handlers use their own
serde types (ADR 0024).

### Interpreted versus compiled

- Ruby, PHP and Elixir: the bootstrap is embedded in `blokctl` and passed on
  the command line; handler files are loaded by path and cached in the worker.
  Elixir workers compile the project's handlers before answering their first
  request.
- Go, Rust, Swift, Java, Kotlin, C# and Dart: a worker program is generated
  under `.blok/build/<lang>/` that links every handler of that language and
  dispatches by handler path. Each handler gets its own namespace (Go/Java/
  Kotlin package, Rust module, SwiftPM target, C# namespace, Dart import
  prefix), so handlers never collide. The build is keyed by a SHA-256 of the
  generated tree and the handler sources; an unchanged project never rebuilds.
  Compiler errors are rewritten to point at the user's own file and line.
- The files of the language beside a handler, and those of the modules its
  contract lists in `uses.modules`, are part of it (BLOK-656). Go, Java, Kotlin,
  Swift and C# compile them in the handler's own package or namespace, so a
  module is compiled once per node that uses it and shares no state between
  nodes. Rust and Dart name them by path, and the build is keyed by their
  contents too. Python and Ruby load them into the node's own module.
- PHP and Elixir have one table of names per process (BLOK-658): the second file
  that declares a name answers `invalid_handler`, never the other node's code,
  and `blokctl check` reports it.
- A worker and its compiler get a UTF-8 locale when the machine names none
  (BLOK-654): a service or a bare container has none, and Ruby, `javac` and `kotlinc` then fail at
  the first accent.
- Third-party packages: ADR 0042.

### Lifecycle

- A language is built the first time one of its nodes runs, exactly once even
  under concurrent requests. `blokctl run` pays only for what it touches.
- `blokctl dev` and `serve` warm every language in parallel at boot: build,
  start the first worker and wait for it to answer.
- A language that cannot build (toolchain missing, compile error) is reported
  at boot; its nodes answer with that error and every other language keeps
  working.
- The pool keeps up to `BLOK_WORKER_POOL_SIZE` processes per language (1 to
  64), by default eight per CPU (8 to 32). A worker holds its slot while it
  waits on the host for `ctx.sql`, so the pool bounds how many requests can
  wait on the database at once. On one CPU, a feed of six statements served
  under a fifth of 400 req/s with two workers when the database was 1 ms away,
  and all of 800 req/s with eight. A database farther away needs more: raise
  `BLOK_WORKER_POOL_SIZE`. Workers start only when every
  running one is busy, so an idle or light project still runs one. Under a burst, a new worker boots in
  the background while the request waits for whichever is first: that worker
  or a busy one freeing up.
- PHP cannot tell an empty map from an empty list; where the contract output
  says `object`, an empty `[]` is returned as `{}`.
- Toolchains are found on `PATH`; `BLOK_<NAME>_BIN` (for example
  `BLOK_RUBY_BIN`, `BLOK_JAVAC_BIN`, `BLOK_NODE_BIN`) overrides one, for the
  workers and for the version checks of `doctor`, `dev`, `run` and `serve`
  alike. Host probe results are
  cached in `~/.cache/blok/binary-probes.json`, keyed by binary path, size and
  mtime.

### Hot reload in `blokctl dev`

`blokctl dev` watches `nodes/` and `workflows/` (the operating system's file
events wake an mtime scan, which runs every 5 s anyway; an mtime poller where
there are no events or with `BLOK_DEV_WATCH=poll`) and acts once a burst of
saves settles. `BLOK_DEV_WATCH=0` turns it off; `serve` never watches.

- A handler edit reloads only that language. Compiled languages rebuild (the
  fingerprint skips an unchanged tree); Ruby, PHP, Elixir, Node.js, Bun and
  Python check the edited file first (`ruby -c`, `php -l`,
  `Code.compile_file`, `node --check`, `bun build --no-bundle`, `compile()`).
  A fresh pool is started and answers before it replaces the old one; requests
  already running finish on the old processes, which exit after the last one.
- A contract or workflow edit, or a handler file added or removed, assembles a
  new engine and HTTP surface and swaps it in atomically. Languages whose
  handler list did not change keep their build and warm workers; the others are
  built before the swap.
- A compile, check or `blokctl check` error is printed (pointing at the user's
  file) and the previous version keeps serving. With no previous good build the
  language's nodes answer with the error until it builds.
- Java and Kotlin build into a content-addressed `.blok/build/<lang>/gen-<hash>/`
  directory (the current and the previous one are kept), because the JVM reads
  classes while it runs and `javac` would otherwise clear them before a build
  that may fail. The other compiled languages leave their artifact untouched on
  a failed build.
- Limits: an interpreted worker that never imported a handler before it broke
  will load the broken file; TypeScript on Node.js has no separate check; a
  request still running on a Swift, Dart or C# worker while that language
  rebuilds may fail if the toolchain rewrites its output in place (Go and Rust
  replace the file, so their old processes are unaffected).

## Consequences

- A scaffolded node in any of the 13 languages runs under `blokctl dev`, `run`
  and `serve` with no extra process to manage.
- Measured on an Apple Silicon laptop (`blokctl dev`, echo node, keep-alive
  HTTP): about 0.45-0.5 ms p50 for every language, 2.2-2.5k requests/s with 16
  concurrent clients (Elixir 1.0-1.6k before the change below), and a workflow
  chaining ten languages in about 7 ms.
- Elixir workers start the BEAM with busy-waiting schedulers off (`--erl "+sbwt
  none +sbwtdcpu none +sbwtdio none"`): the default spinning cost CPU the host
  and the other workers need.
  `serve --memory`, echo node, 4 workers, 16 clients on the same laptop: 18.6k
  -> 22.3k requests/s, and the BEAM processes used 2.4 s -> 0.8 s of CPU for
  6,000 requests. In a 2-CPU Linux container the same load used 18% less CPU
  (p99 2.4 -> 1.9 ms, throughput unchanged); with Node.js loaded at the same
  time, Elixir went 16.5-19.1k -> 19.6-22.5k and Node.js 21.8-24.1k ->
  25.1-26.0k requests/s. A handler's own processes still get every scheduler.
  In the 13-language deploy image (BLOK-41) the flags cut BEAM CPU per request
  by 30% and p99 from 21 to 13 ms, with no CPU at idle.
- An Elixir pool runs one BEAM (`max_processes` 1, BLOK-41). It runs each
  request in its own Erlang process on every CPU (ADR 0025), so the pool's
  second process, one per CPU, added only its memory (about 58 MiB each). In
  the 13-language image at 2 and 4 CPUs, one BEAM served the same or more
  requests than two or four, with p99 14 -> 9 ms and 12 -> 8 ms, and the
  Elixir pool's memory went from 118 and 235 MiB to 60 MiB
  ([docs/performance/elixir-full-image.md](../performance/elixir-full-image.md)).
- First build of a language, toolchain caches cold: Go 0.4-0.6 s, Java 0.4 s,
  Rust 0.7-2.3 s, Dart 1.2 s, C# 1.9 s, Swift 2.7 s, Kotlin 2.7 s. With an
  unchanged project every language is ready about 0.4 s after boot (Elixir's
  BEAM start is the slowest).
- Memory per worker process: Go and Rust 2-7 MB, Swift 6-13 MB, Dart 14-17 MB,
  Ruby 18 MB, PHP 26 MB, JVM 40-60 MB, .NET 47-58 MB, BEAM about 70 MB.
- `.blok/build/` is a cache: it is git- and docker-ignored. `blokctl build
  [--lang <lang>] [--out <dir>]` compiles it without serving; `--out` copies
  only what each worker needs at run time (the fingerprint plus the binary,
  classes, jar or `out/`, see `PolyLang::runtime_files`; for Java and Kotlin,
  from each finished `gen-*` generation).
- `blokctl deploy init` writes a multi-stage Dockerfile: one build stage per
  compiled language enabled in `blok.json`, on its official toolchain image
  (`golang`, `rust`, `swift`, `eclipse-temurin` + `kotlinc`, `dotnet/sdk`,
  `dart`), runs `blokctl build --lang <lang> --out /blok-dist`; the final
  `debian:trixie-slim` stage copies those results and installs only the
  run-time: `openjdk-21-jre-headless` (Java, Kotlin), the .NET runtime of the
  SDK's version (C#), `ruby`, `php-cli`, `elixir`, the Swift `.so` libraries;
  nothing for Go, Rust and Dart. Every stage uses `WORKDIR /app`, because a
  worker build records absolute handler paths (they are part of its
  fingerprint and its dispatch table).
- `blokctl serve` probes the host catalog only for non-polyglot runtimes: the
  catalog binary of a polyglot language is its compiler. It starts every
  polyglot worker before it binds and fails the boot, naming the language,
  if one cannot run. `blokctl dev` still probes the toolchains (it rebuilds on
  edits) and warms the workers in the background. Without an SDK,
  `dotnet --version` fails, so the C# worker reuses the `TargetFramework` of
  its previous build to keep the prebuilt fingerprint.
- The polyglot e2e suite (`BLOK_POLYGLOT_E2E=1 cargo test -p blok-triggers
  --test polyglot_e2e`, stage 6 of `scripts/ci-rust-local.sh`) builds and runs
  all ten languages wherever the toolchain exists, and reports the others as
  skipped. `BLOK_POLYGLOT_REQUIRE=all` (or a comma list of slugs such as
  `go,java`) fails each named language that would be skipped instead; the
  `Polyglot Workers E2E` job of `.github/workflows/rust-core.yml` installs every
  toolchain and runs with it, so no language can regress green. On macOS every toolchain comes from homebrew/core without sudo
  (`brew install ruby php elixir go openjdk@21 kotlin dotnet dart-sdk`; Swift
  ships with the Xcode command line tools).
