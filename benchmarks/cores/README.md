# Core benchmark: how to build and run

What is measured, the matrix, the fairness rules and the JSON format are in
[`SPEC.md`](SPEC.md). This file is the runbook.

```txt
benchmarks/cores/
├── SPEC.md
├── README.md
├── compare.ts              # prints the comparison tables from results/*.json
├── blok-ts/bench.mjs       # blok-ts harness (Blok 2.x runner, built dist, Node 24)
├── workers/                # the shared gRPC echo workers (blok-ts and blok-rs call these)
│   ├── start.sh            # build if needed, start all three, wait for Health
│   ├── stop.sh             # stop them by saved PID
│   ├── health.mjs          # NodeRuntime/Health probe used by start.sh
│   ├── go/                 # sdks/go (go.mod replace), port 50101
│   ├── python3/            # sdks/python3 (bin/serve.py + nodes/echo/node.py), port 50102
│   └── rust/               # sdks/rust (path dependency, --release), port 50103
└── results/                # <core>.json per harness; smoke-*.json are git-ignored
```

## Prerequisites

- Node 24 and Bun 1.4+ (the repo toolchain), `bun install --frozen-lockfile` done at the repo root.
- Go 1.24+, Rust stable (cargo), `uv` and a Python 3.11+ (`python3` by default;
  set `BLOK_BENCH_PYTHON=/path/to/python3.x` to pick another).
- Ports 50101-50103 free.

## 1. Build Blok (the dist the harness runs)

The harness imports `@blokjs/core` and `@blokjs/core/runtime`, whose package
`exports` point at `dist/`. Build the way CI does, from the repo root:

```bash
bunx nx run-many -t build -p @blokjs/core && bun run scripts/fix-esm-extensions.ts
# or the whole monorepo: bun run build
```

`fix-esm-extensions.ts` rewrites the relative imports in `dist/` to the `./x.js`
form Node's ESM loader needs. The harness refuses to start if `@blokjs/core`
does not resolve to a `dist/` file.

## 2. Workers

```bash
benchmarks/cores/workers/start.sh   # builds (incremental), starts, waits for Health
benchmarks/cores/workers/stop.sh
```

| Worker | Port | Built from | Started as |
|---|---|---|---|
| go | 50101 | `sdks/go` via `replace` in `workers/go/go.mod`, plain `go build` → `workers/go/dist/echo-worker` | `blok.ListenAndServe` with `BLOK_TRANSPORT=grpc HOST=127.0.0.1 GRPC_PORT=50101 LOG_LEVEL=WARN`; node = `blok.DefineNode` |
| python3 | 50102 | `sdks/python3/requirements.txt` into the venv `workers/python3/python3_runtime` (uv) | the SDK's own `sdks/python3/bin/serve.py` with `BLOK_NODES_DIR=workers/python3/nodes`, `BLOK_TRANSPORT=grpc HOST=127.0.0.1 GRPC_PORT=50102 LOG_LEVEL=WARN`; node = `@node` + pydantic |
| rust | 50103 | `sdks/rust` (path dependency, `features = ["grpc"]`), `cargo build --release` → `workers/rust/dist/release/echo-worker` | `ServerConfig::from_env()` + `grpc_server::serve_grpc_on` with `BLOK_TRANSPORT=grpc GRPC_HOST=127.0.0.1 GRPC_PORT=50103 RUST_LOG=warn`; node = `TypedNode` |

`blokctl dev` starts SDK workers with the same `BLOK_TRANSPORT=grpc`,
`GRPC_PORT` and `HOST` variables (it binds `0.0.0.0`; the benchmark binds
`127.0.0.1`), and keeps its python venv in a `python3_runtime` folder too. PIDs
and logs are in `workers/.run/`.
Each worker serves one node, `echo`: `{value}` in, `{value}` out.

Build outputs live in `dist/` and the venv in `python3_runtime/` because the
root Biome config does not read `.gitignore` but does ignore those names, so
`bun run lint:check` stays green with everything built.

## 3. blok-ts

From the repo root, with the workers running:

```bash
node benchmarks/cores/blok-ts/bench.mjs                    # full run  -> results/blok-ts.json
node benchmarks/cores/blok-ts/bench.mjs --quick            # smoke     -> results/smoke-blok-ts.json
node benchmarks/cores/blok-ts/bench.mjs --scenario grpc-rust --quick --out /tmp/x.json
```

Flags: `--scenario inproc|grpc-go|grpc-python3|grpc-rust|all` (default `all`),
`--quick` (every count / 10), `--out <path>`. The process exits non-zero if any
measured run failed its check.

What it runs:

- **Path.** Each run is `ManualTrigger.dispatch(name, {value})`, Blok's
  programmatic trigger: a fresh `Configuration.init` with the preloaded
  workflow, `createContext` (where `ctx.env` and the allowlist are decided),
  the middleware chain, then `TriggerBase.run` (RunTracker, `Runner`,
  `RunnerSteps`, the Mapper resolving the `{$ref}` inputs, state persistence)
  and the node: the in-process `defineNode` node, or `GrpcRuntimeAdapter`
  (unary `NodeRuntime/Execute`) for `runtime.*` steps. Every trigger in the
  repo (HTTP, MCP, webhook, SSE, cron) runs this same sequence per event.
  After each cell the harness reads the last run back from the RunTracker and
  checks it completed K steps on the expected runtime; that check is in the
  output's `notes`.
- **Workflow.** Typed-handle DSL: `workflow(name, { trigger: { manual: {} } }, (args) => …)`,
  step 1 `{ value: args.body.value }`, step i `{ value: prev.value }`.
  `inproc` uses a `defineNode` node with Zod input/output schemas; `grpc-*`
  use `runtimeNode("echo", "runtime.<kind>")`. Hosts/ports come from
  `RUNTIME_<KIND>_HOST` / `RUNTIME_<KIND>_GRPC_PORT`, as in a Blok project.
- **env.** `env=all` is Blok as shipped: `ctx.env` is `process.env` and every
  gRPC call carries all of it (the count and byte size are written to `notes`;
  they depend on the shell you start the harness from). `env=none` sets
  `BLOK_NODE_ENV_ALLOW=BLOK_BENCH_DUMMY`, so one variable crosses. `inproc` is
  recorded as `env=none` (nothing is serialized).
- **Quiet, no persistence.** `BLOK_LOG_LEVEL=warn`, `BLOK_TRACE_STORE=memory`
  (tracing stays on, in memory; Blok's default outside tests is SQLite),
  `BLOK_DOTENV_DISABLED=1`, and any `OTEL_EXPORTER_OTLP_*` variable is removed.
- **Result check.** The clock stops when `dispatch()` resolves; then the result
  must be `{ value: <the same P-char string> }`. A failure is an error, not a
  sample. `rss_mb` is `process.memoryUsage().rss` right after the cell.

One adaptation, stated in `notes`: `ManualTrigger.dispatch()` returns
`ctx.response.data`, which is `undefined` when the last step is a `runtime.*`
step (those leave their raw output on `ctx.response`; `HttpTrigger` wraps it
with `normalizeResponseEnvelope`, `ManualTrigger` does not). The harness
subclasses `ManualTrigger` and applies that same wrap after `run()`.

## 4. newblok-go

The New Block harness imports New Block's own packages, so it lives in a
New Block checkout (well-prado/new-blok at b19b64a0), under
`benchmarks/cores/` there, and is not part of this repository yet. It runs the
public in-process API in memory mode (`flow.Define` -> `Lower` -> `app.New` ->
`execution.NewRunner` -> `Runner.Run`) and, for `grpc-node`, New Block's own
Node.js worker over its streaming protocol. In that checkout:

```bash
(cd runtime/nodejs && npm ci --ignore-scripts && npm run build)
go build -o benchmarks/cores/bin/newblok-cores ./benchmarks/cores
benchmarks/cores/bin/newblok-cores --out <blok>/benchmarks/cores/results/newblok-go.json
```

It does not use the shared workers. Result file:
`benchmarks/cores/results/newblok-go.json`.

## 5. blok-rs

blok-rs is a minimal core written in Rust for this benchmark (tokio, tonic,
mimalloc, Python embedded with PyO3 and JS with QuickJS). It lives in its own
repository (`~/Projects/blok-core-rs`, local for now). There:

```bash
cargo build --release && cargo test
./target/release/blok-rs bench --scenario all --out <blok>/benchmarks/cores/results/blok-rs.json
```

Result file: `benchmarks/cores/results/blok-rs.json`. It calls the same three
workers, so start them with `workers/start.sh` first.

What the shared workers need from a caller (checked against all three):

- gRPC unary `/blok.runtime.v1.NodeRuntime/Execute`, plaintext, on
  `127.0.0.1:50101|50102|50103`. Proto: `proto/blok/runtime/v1/runtime.proto`
  (canonical; the SDKs carry identical copies).
- `ExecuteRequest.node.name = "echo"` is required (empty name: Go and Python
  answer `INVALID_ARGUMENT`, Rust answers `success=false`).
- `ExecuteRequest.inputs` = the UTF-8 JSON bytes of the object
  `{"value":"<P chars>"}`, not wrapped in `{"inputs": …}`. Nothing else is
  needed: `node.type`, `step`, `trigger`, `state`, `workflow`, `options` may be
  left empty.
- To give the Rust worker the same work blok-ts gives it, also send
  `options.deadline_ms = 30000` (Blok's default): the Rust SDK wraps the handler
  in a tokio timeout only when it is > 0. Go and Python ignore it.
- Response: `success` must be true; `data` is UTF-8 JSON bytes of
  `{"value": …}` (decode it, do not byte-compare: Python writes `{"value": "…"}`
  with a space); `content_type` is `application/json`; on failure `success` is
  false and `error` (NodeError) carries `code` and `message`.
- The Go worker decodes `inputs` with `json.Unmarshal` into a struct, so a
  missing or misnamed `value` is NOT an error there: it answers success with
  `{"value":""}`. The SPEC result check is what catches it.
- Readiness: `/blok.runtime.v1.NodeRuntime/Health` (not `grpc.health.v1`),
  `status = SERVING`, `registered_nodes` contains `echo`.
- The Python SDK's gRPC server has 10 threads (SDK default, not settable by
  env), so it runs at most 10 calls at once under `c64`.

For reference, blok-ts sends per call: `node {name, type: "runtime.<kind>"}`,
`inputs`, `step {name: "sN", index, total, depth}`, `trigger.body` = the run
input JSON (so P bytes again, on every step), empty trigger maps,
`state.vars = "{}"`, empty `state.previous_output`, `state.env` (whole
environment or 1 variable), `workflow {run_id, name, path}`,
`options {deadline_ms: 30000, capture_metrics: true}`.

## 6. Compare

```bash
node benchmarks/cores/compare.ts                 # every results/*.json except smoke-*
node benchmarks/cores/compare.ts --smoke         # only smoke-*.json (harness check)
node benchmarks/cores/compare.ts path/to/dir     # another directory
bun benchmarks/cores/compare.ts                  # same, with Bun
```

Node prints a `MODULE_TYPELESS_PACKAGE_JSON` warning (the repo root has no
`"type": "module"`); add `--disable-warning=MODULE_TYPELESS_PACKAGE_JSON` to
hide it. Output: one markdown table per (steps, payload, mode), one row per
scenario + env, a column group (p50, p99, runs/s, RSS) per core; then the
per-step overhead, `(p50 at K=10 − p50 at K=1) / 9` in `seq` at P=1024; then
each core's notes.

## 7. Final measurement (3 rounds, by median)

One pass per core is at the mercy of whatever else the machine does in that
minute, so the final numbers are the median of 3 rounds, with the order of the
cores rotated each round and each core started only once the machine is quiet:

```bash
NEWBLOK_DIR=/path/to/new-blok benchmarks/cores/run-rounds.sh main
node benchmarks/cores/merge-rounds.ts            # results/rounds/r1..r3 -> results/<core>.json
node benchmarks/cores/compare.ts
```

`merge-rounds.ts` keeps every SPEC field (median per cell, errors summed) and
adds `rounds`, `p50_min_us` and `p50_max_us` so the spread stays visible.
Nothing else heavy on the machine (no builds, no other agents), and never two
harnesses at once.

## 8. The control: the same minimal core in three languages

`ts-min/` (TypeScript on Node) and `go-min/` (Go) are line-for-line ports of
blok-rs: same JSON workflow, same `$ref` resolution, same gRPC requests (byte
for byte, checked against captures), same checks and counts. Comparing them
separates the cost of the language from the cost of each engine's design:
blok-ts against ts-min is design (same language), ts-min against go-min and
blok-rs is language (same design).

```bash
(cd benchmarks/cores/go-min && go build -o bin/go-min .)
benchmarks/cores/run-rounds.sh min
node benchmarks/cores/merge-rounds.ts benchmarks/cores/results/rounds-min benchmarks/cores/results/min
node benchmarks/cores/compare.ts benchmarks/cores/results/min
```

The results and what they mean are in [RESULTS.md](RESULTS.md).

## Lint

`bun run lint:check` scans `results/` too (the root Biome config does not read
`.gitignore`). The blok-ts harness writes tab-indented JSON that Biome accepts
as is. Result files written by other tools (2-space JSON) fail the format
check; run `bunx biome format --write benchmarks/cores/results` after copying
them in.
