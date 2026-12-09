# Core benchmark: results (2026-12-09)

Apple M4, 10 cores, 24 GB, macOS, loopback. Every number is the median of 3
rounds, with the order of the cores rotated each round and each core started
only with the machine quiet (1-minute load under 3). Workload: `echo-K` (K
steps, each returns its input), P = 1,024 bytes unless noted. 0 errors in every
cell. Raw files: `results/` (Blok, New Block, blok-rs) and `results/min/`
(the control). How to rerun: [README.md](README.md), sections 7 and 8.

## The cores

| core | what it is |
| --- | --- |
| **blok-ts** | Blok 2.x today (`origin/main` 4532dc20), run through `ManualTrigger`: fresh `Configuration` per run, middleware, RunTracker (memory store), Zod per step, `trigger.body` + env in every gRPC request. |
| **newblok-go** | New Block (Go), public in-process API, memory mode; schema validation and a deep copy per step; Node worker over its own streaming protocol. |
| **blok-rs** | A minimal core in Rust written for this test (tokio, tonic, mimalloc), plus Python (PyO3) and JS (QuickJS) embedded in the process. |
| **ts-min**, **go-min** | The control: blok-rs ported line for line to TypeScript (Node 24) and Go. Same workflow, same `$ref` resolution, same gRPC requests byte for byte. |

blok-ts against ts-min is the cost of **design** (same language). ts-min
against go-min and blok-rs is the cost of **language** (same design).

## Latency of one run, p50 in µs (one run at a time)

| path | Blok today | same design in TS | same in Go | same in Rust | New Block |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 step in the process | 123 | 0.3 | 0.1 | 0.2 | 10.3 |
| each extra step in the process | 48 | 0.1 | 0.1 | 0.1 | 10.3 |
| 1 step on the Go worker (gRPC) | 351 | 146 | 101 | 98 | – |
| 1 step on the Python worker | 388 | 156 | 115 | 112 | – |
| 1 step on the Rust worker | 333 | 80 | 52 | 54 | – |
| 10 steps of 64 KB on the Rust worker | 5,716 | 2,281 | 2,280 | 1,513 | – |
| 1 step on New Block's Node worker | – | – | – | – | 105 |

Blok is measured with the env allowlist on (1 variable). With the whole
environment in every request (the default today) each call costs 10 to 20 %
more.

## Throughput with 64 runs at once, runs/s (1 step)

| path | Blok today | same in TS | same in Go | same in Rust | New Block |
| --- | ---: | ---: | ---: | ---: | ---: |
| in the process | 8,029 | 3.2 M | 3.1 M | 9.0 M | 128,425 |
| Go worker | 4,402 | 12,745 | 13,014 | 13,246 | – |
| Python worker | 4,249 | 10,572 | 10,569 | 10,881 | – |
| Rust worker | 4,464 | 26,697 | 79,141 | 53,820 | – |
| New Block's Node worker | – | – | – | – | 24,377 |

With the Go and Python workers all three lean cores reach the same number: the
worker is the limit (the Python SDK serves at most 10 calls at once). Only the
Rust worker is fast enough to show the core.

## Memory (resident, MB, over the run)

Blok today 220 to 1,414 · TS control 104 to 365 · Go control 16 to 33 ·
Rust 9 to 36 · New Block 22 to 52.

## Python and JS inside the process (blok-rs only)

| node in | 1 step, p50 µs | each extra step | 64 at once, runs/s |
| --- | ---: | ---: | ---: |
| Python worker over gRPC | 112 | 111 | 10,881 |
| Python embedded (PyO3) | 1.3 | 0.8 | 321,825 |
| JS embedded (QuickJS) | 0.5 | 0.4 | 6.7 M |

Go can embed Python and JS too (cgo, goja); that was not measured.

## What the numbers say

1. **Blok's cost is design, not language.** On a gRPC call to the Rust worker,
   Blok takes 333 µs and the same work in lean TypeScript takes 80 µs: about
   250 µs (75 %) is the engine's own work per run and per step. In the process
   it is 123 µs against 0.3 µs. Blok also stops at about 4,500 runs/s on any
   worker, where the same language reaches 12,700 to 26,700.
2. **Language comes second.** Lean TypeScript against lean Go or Rust: about
   1.5x per call (80 against 52 µs) and 2 to 3x throughput, and only when the
   worker is fast. When the worker is the limit the three are equal.
3. **Rust and Go tie on latency.** Go's gRPC stack gave more throughput on the
   fast worker (79,000 against 54,000 runs/s); Rust was faster with 64 KB
   payloads (1.5 against 2.3 ms) and is the only one measured with Python and
   JS in the process, where a step costs 1 µs instead of 100.
4. **Memory**: TypeScript uses about 10x what Go or Rust use; Blok today
   reaches 1.4 GB.

## Limits of this test

- Echo nodes. A node that does real work (I/O, a model call) adds its own time,
  and for many workflows that dwarfs every number above.
- One machine, loopback; no real network.
- Blok runs with run tracing in memory; its default outside tests is SQLite,
  which costs more per step and was not measured.
- The TS and Go controls share strings between steps (they cannot be changed in
  those languages); blok-rs copies them. This only shows in the 64 KB
  in-process case.
- The TS control's memory includes about 30 MB for Node's type stripper.
- New Block measures a different protocol (one stream per worker) and validates
  schemas and copies values on every step.

## Found along the way

- **Blok**: `ManualTrigger.dispatch` returns `undefined` when the last step is
  `runtime.*` (HttpTrigger wraps the result with `normalizeResponseEnvelope`,
  ManualTrigger does not).
- **Blok**: memory grows to about 1 GB in these cells; the in-memory run store
  keeps the last 1,000 runs with every step's input and output.
- **Blok Python SDK**: its gRPC server has a fixed pool of 10 threads, not
  configurable.
- **New Block**: the shipped Node worker serves at most 4,096 calls per
  generation (replay bound of 8,192 entries) and then fails with
  `RESOURCE_EXHAUSTED`.
