# go-min: a minimal Blok workflow core in Go

A copy of the Rust core `blok-rs` (`~/Projects/blok-core-rs`), written in Go and
kept as close to it as possible. The core benchmark
([`../SPEC.md`](../SPEC.md)) can then tell how much of a gap comes from the
language and how much from each engine's design. Core id: `go-min`. It is a
benchmark spike, not a product.

What it mirrors from blok-rs:

| blok-rs | go-min |
|---|---|
| `src/workflow.rs`: Blok v2 JSON subset parser, `$ref` compiled at load | `core/workflow.go`: same subset, same rejections, same error paths |
| `src/engine.rs`: load and bind once, `run(input)` runs the steps in order and keeps the step outputs | `core/engine.go` |
| `src/adapters/native.rs`: `echo` as a native fn | `core/native.go` |
| `src/adapters/grpc.rs`: one tonic `Channel` per worker, same `ExecuteRequest` fields | `core/grpc.go`: one `*grpc.ClientConn` per worker (grpc-go v1.80.0, Blok's own stubs from `sdks/go/genpb` through a `replace`) |
| `src/bench.rs`: matrix, counts, warmups, `seq`/`c64` drivers, checks, notes | `bench.go`, `sysinfo.go`, `main.go` |

Scenarios: `inproc`, `grpc-go`, `grpc-python3`, `grpc-rust`. go-min has no
embedded runtimes, so it has no `embed-*` scenarios.

## Build, test, run

Requires Go 1.24 or later (tested with go1.27.1). Plain `go build`; GOMAXPROCS
and GOGC stay at their defaults.

```sh
cd benchmarks/cores/go-min
go build -o bin/go-min .          # bin/ is git-ignored
go vet ./... && go test ./...

# Byte-level check against blok-rs (optional): same requests on the wire
BLOK_RS_BIN=~/Projects/blok-core-rs/target/release/blok-rs go test ./core -run WireBytes -v
```

The shared workers on ports 50101, 50102 and 50103 must already be running
(`../workers/start.sh`). go-min never starts or stops them.

```sh
# Smoke run (every count divided by 10). Not a measurement.
./bin/go-min bench --scenario all --quick --out ../results/smoke-go-min.json

# Final run, alone on the machine
./bin/go-min bench --scenario all --out ../results/go-min.json
```

`--scenario` takes `all`, one name, or a comma list. A gRPC scenario whose
worker does not answer `Health` with `SERVING` is skipped, and the reason goes
into `notes`. `--note <text>` (repeatable) adds a note.

| Option | Env var | Default |
|---|---|---|
| `--host` | `GO_MIN_GRPC_HOST` | `127.0.0.1` |
| `--go-port` | `GO_MIN_GO_PORT` | `50101` |
| `--python3-port` | `GO_MIN_PYTHON3_PORT` | `50102` |
| `--rust-port` | `GO_MIN_RUST_PORT` | `50103` |
| `--deadline-ms` | `GO_MIN_DEADLINE_MS` | `30000` |

Other commands: `go-min gen-echo --steps K --type runtime.rust` prints the
echo-K workflow. The output is byte-identical to `blok-rs gen-echo`.
`go-min run [--input '<json>'] workflow.json` runs one workflow.

## Where go-min differs from blok-rs

Each difference is also written into the report's `notes`.

- **Strings are shared, not copied.** Go strings are immutable, so resolving
  a `$ref` shares the referenced string. blok-rs clones P bytes on every
  step. Maps and slices are still deep-copied, so a node still owns its
  inputs. This shows most in the inproc K=10 P=65536 cell.
- **JSON values** are `encoding/json`'s `any` (`map[string]any`, `[]any`,
  `string`, `float64`, `bool`, `nil`). blok-rs uses `serde_json::Value`. The
  workflow document is decoded with `UseNumber`, so a `$ref` path index must
  be an integer literal, as with serde's `as_u64`.
- **Inputs are encoded with `json.Marshal`.** It escapes `<`, `>`, `&` and
  U+2028/U+2029 inside strings; serde_json does not. The echo payload is all
  `x`, so the bytes on the wire are the same.
- **Memory.** Go's allocator and garbage collector run at default settings.
  blok-rs uses mimalloc and has no GC. Go's GC runs during the measured phases.
- **Concurrency.** Goroutines on GOMAXPROCS threads; blok-rs uses tokio tasks
  on 10 worker threads. Nodes are plain synchronous calls; blok-rs boxes a
  future for each native call. `Workflow.Run` takes a `context.Context`.
- **Input expressions** are an interface with one type per case. blok-rs
  uses an enum and a `match`.
- **Deadline.** Each call gets a `context.WithTimeout(30 s)`: grpc-go sends
  the `grpc-timeout` header and runs a client-side timer. tonic's
  `set_timeout` does the same.
- **gRPC client.** grpc-go's defaults apply: BDP-based dynamic flow-control
  windows, TCP_NODELAY (Go's default), and transparent retry for RPCs that
  never reached the server. There is no retry policy.
- **RSS** comes from `ps -o rss= -p <pid>`. blok-rs reads mach `task_info`
  through the memory-stats crate. On macOS both report the same
  `resident_size`.
- **`commit`** is the blok-bench HEAD short sha (blok-rs reports its own
  repo's).

## What the gRPC request carries

The same fields as blok-rs, and nothing more:

- `node {name, type}`
- `inputs` (JSON bytes, unwrapped)
- `step {name, index, total, depth 0}`
- `workflow {run_id, name}`
- `options {deadline_ms 30000, capture_metrics true}`
- a 30 s gRPC deadline

There is no `trigger` and no `state` message.

Two tests check this:

- `core/grpc_test.go` decodes the requests that reach an in-process capture
  server and asserts each field.
- With `BLOK_RS_BIN` set, `TestWireBytesMatchBlokRs` sends the same echo-3
  run (P = 1024) from go-min and from `blok-rs run`. It then checks that every
  `ExecuteRequest` is byte-identical once the run ids match, and that both
  carry a ~30 s deadline.
