# Core benchmark: one workload, three cores

This benchmark asks one question: **how much does the workflow core itself cost,
and how much does the language it is written in change that?** It runs the same
workflow on three cores, on the same machine, one after the other:

| Core id | What it is | Where |
|---|---|---|
| `blok-ts` | Blok 2.x runner (TypeScript), built `dist`, on Node 24 | this repo, `benchmarks/cores/blok-ts/` |
| `newblok-go` | New Block engine (Go), in memory mode | `well-prado/new-blok`, harness in `benchmarks/cores/` of a local clone |
| `blok-rs` | Minimal Rust core written for this benchmark | separate local repo `~/Projects/blok-core-rs` |

It measures the engine, not HTTP. Every harness starts a workflow run through
the core's own API (no HTTP trigger). HTTP server speed by language is a
different, already published question (TechEmpower).

## The workload

`echo-K`: a workflow with `K` sequential steps. Every step calls the node
`echo`, whose input is `{ "value": <string> }` and whose output is the same
object, `{ "value": <same string> }`.

- Step 1 gets `value` from the run input. Step `i` gets `value` from step
  `i - 1`'s output. The run's result is step `K`'s output.
- The run input is `{ "value": "<P characters of 'x'>" }`.
- Every harness checks the result of every measured run: `value` must be the
  same `P`-character string. A run that fails the check is an error, not a sample.

## Where the node runs (scenarios)

| Scenario | Node runs | Cores |
|---|---|---|
| `inproc` | In the core's own language and process (TS `defineNode`, Go `node.Define`, a Rust fn) | all three |
| `grpc-go` | Blok Go SDK worker, over Blok's `blok.runtime.v1.NodeRuntime/Execute` (unary) | `blok-ts`, `blok-rs` |
| `grpc-python3` | Blok Python SDK worker, same protocol | `blok-ts`, `blok-rs` |
| `grpc-rust` | Blok Rust SDK worker, same protocol | `blok-ts`, `blok-rs` |
| `grpc-node` | New Block's own Node.js worker, over its own stream protocol | `newblok-go` |
| `embed-python` | A Python function called inside the core's process (PyO3) | `blok-rs` |
| `embed-js` | A JavaScript function called inside the core's process (QuickJS or V8) | `blok-rs`, optional |

`blok-ts` runs every `grpc-*` scenario twice:

- `env=all` is Blok as it ships, which sends the whole process environment on every call.
- `env=none` restricts the environment with `BLOK_NODE_ENV_ALLOW` to one harmless name.

`blok-rs` sends only what the node needs (node ref, step info, run id and the
inputs) and records `env=none`. This separates the cost of Blok's current
payload design from the cost of the core's language.

### The shared gRPC workers

They live in `benchmarks/cores/workers/` of this repo and are shared by
`blok-ts` and `blok-rs`, so both cores call the exact same processes:

| Worker | Port | Built from |
|---|---|---|
| `go` | 50101 | `sdks/go` |
| `python3` | 50102 | `sdks/python3` |
| `rust` | 50103 | `sdks/rust` (release build) |

Each worker serves one node, `echo`, with the behaviour above. The workers are
started by `workers/start.sh` and stopped by `workers/stop.sh`. `start.sh` waits
until each port answers `Health`.

## Matrix and modes

Every scenario runs these cells:

| steps (K) | payload (P) | modes |
|---|---|---|
| 1 | 1024 | `seq`, `c64` |
| 10 | 1024 | `seq`, `c64` |
| 10 | 65536 | `seq` (only `inproc`, `grpc-rust` and `grpc-node`) |

- `seq`: one run at a time. 200 warmup runs (not recorded), then 2,000 measured runs.
  For `P = 65536` use 500 measured runs.
- `c64`: 64 runs in flight at all times. 200 warmup runs, then 5,000 measured runs.
  Throughput is measured runs divided by the wall time of the measured phase.
- A run's latency is the wall time from "start the run" to "result available",
  measured with a monotonic clock, in microseconds.
- `--quick` divides every count by 10, for smoke tests only.

## Fairness rules

- Optimized builds only. Blok: the built `dist` (no TypeScript transpiling at
  run time), on Node 24. Go: plain `go build`. Rust: `--release`.
- No persistence. If a core journals or stores runs, use its in-memory mode and
  say which one in `notes`.
- No telemetry export and no per-step logging: no `OTEL_EXPORTER_OTLP_ENDPOINT`,
  and log level `warn` or quieter.
- Nothing else heavy runs on the machine during the final measurement. Final
  numbers are taken by running the cores one after the other, never at once.
- Report what each core really does. If a core cannot run a scenario, leave it
  out and say why in `notes`. Never fake a scenario.

## Output

Each harness writes one JSON file, `results/<core>.json`:

```json
{
  "core": "blok-ts",
  "runtime": "node 24.22.1",
  "machine": "Apple M4, 10 cores, 24 GB",
  "date": "2026-12-09T15:00:00Z",
  "commit": "4532dc20",
  "notes": ["free text: anything that makes a number mean something different"],
  "results": [
    {
      "scenario": "inproc",
      "env": "none",
      "steps": 1,
      "payload_bytes": 1024,
      "mode": "seq",
      "runs": 2000,
      "errors": 0,
      "p50_us": 0, "p90_us": 0, "p99_us": 0, "max_us": 0, "mean_us": 0,
      "throughput_rps": 0,
      "rss_mb": 0
    }
  ]
}
```

- Percentiles use nearest-rank on the sorted samples.
- `rss_mb` is the core process's resident memory right after the cell, in MB.
  Worker memory is not included.
- `env` is `all`, `none`, or `none` for scenarios with no environment at all.
- `throughput_rps` is `runs / measured seconds` in both modes.

`compare.ts` reads every `results/*.json` and prints the comparison tables.
