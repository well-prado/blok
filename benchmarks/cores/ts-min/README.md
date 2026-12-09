# ts-min

A minimal workflow core in TypeScript, written for the core benchmark
([`../SPEC.md`](../SPEC.md)). It copies the design of `blok-rs`
(`~/Projects/blok-core-rs`) one piece at a time. Both cores run the same
workload with the same design, so the gap between them comes from the
language, not from the engine. Core id: `ts-min`.

It runs with plain `node` 24. Node strips the TypeScript types itself, so the
code uses only erasable syntax, and there is no build step.

## Run

The shared workers (`../workers/start.sh`, ports 50101 to 50103) must already
be running. From the repo root:

```sh
# smoke run (every count divided by 10)
node benchmarks/cores/ts-min/bench.ts --scenario all --quick --out benchmarks/cores/results/smoke-ts-min.json

# full run
node benchmarks/cores/ts-min/bench.ts --scenario all --out benchmarks/cores/results/ts-min.json
```

- Scenarios: `inproc`, `grpc-go`, `grpc-python3`, `grpc-rust`, or `all`, or a
  comma-separated list.
- Other options: `--host`, `--go-port`, `--python3-port`, `--rust-port`,
  `--deadline-ms`, and `--note <text>` (you can repeat it). Run `--help` to see
  them all.

## Files

| ts-min | blok-rs | What it does |
|---|---|---|
| `workflow.ts` | `src/workflow.rs` | Parses the Blok v2 JSON subset, compiles `{"$ref"}` inputs once, resolves them on each run, and generates `echo-K` |
| `engine.ts` | `src/engine.rs` | Loads and binds a workflow once. `Workflow.run(input)` runs the steps in order and keeps each step's output for the whole run |
| `adapters/native.ts` | `src/adapters/native.rs` | The `echo` node for `type: "module"`, as an async function |
| `adapters/grpc.ts` | `src/adapters/grpc.rs` | Calls `NodeRuntime/Execute` with `@grpc/grpc-js` and `@grpc/proto-loader`, through one `Client` per worker |
| `bench.ts` | `src/bench.rs`, `src/main.rs` | The SPEC matrix, the counts, the `seq` and `c64` drivers, the result checks, the notes and the JSON report |
| `sysinfo.ts` | `src/sysinfo.rs` | RSS, machine, date and commit |
| `package.json` | | Sets `"type": "module"`, so Node does not warn about an untyped module |

## Same as blok-rs

- **Workflow:** the `echo-K` text is byte-identical to `blok-rs gen-echo` for
  K = 1 and 10 and every step type. The parser accepts and rejects the same
  documents with the same error texts. Only two kinds of text differ: the
  message from the JSON parser itself, and the core's own name inside two
  error texts.
- **Requests:** the encoded `ExecuteRequest` is byte-identical to the one
  blok-rs sends. It carries `node {name, type}`, the inputs as unwrapped JSON
  bytes, `step {name, index, total, depth 0}`, `workflow {run_id, name}` and
  `options {deadline_ms 30000, capture_metrics true}`. There is no `trigger`
  and no `state`. Each call has a 30 s deadline.
  - prost skips any field that holds its proto3 default value. protobufjs
    writes every field present on the object, even `""`, `0` or `false`. So
    ts-min leaves those fields off the object, including `index` on step 0.
  - How this was checked: a scratch gRPC server recorded the raw request
    bytes from `blok-rs run` and from ts-min, for the same echo-K workflows
    (K = 10 with P = 1024, K = 10 with P = 65536, and K = 1). The two match
    field for field and byte for byte. The run id is masked because it
    contains the process id.
- **The rest:**
  - The matrix, the warmup and measured counts, and `--quick`.
  - Each result is checked after the clock stops.
  - Percentiles use nearest rank. Latency is reported in µs with 3 decimals,
    throughput and RSS with 1.
  - The same output fields, the same per-cell error notes, and the same
    `run-<pid>-<n>` run ids.
  - One connection per worker, opened eagerly with a 2 s timeout and checked
    with `Health` before the scenario starts. It is closed after the scenario.

## Where ts-min differs from blok-rs, and why

1. **Threads.** Node runs all JavaScript on one thread. ts-min uses no
   `worker_threads` and no `cluster`, because a Node core does not.
   - In `c64`, 64 async loops share the one event loop. They overlap the time
     spent waiting on the workers, but all the CPU work runs on one thread:
     input resolution, JSON, protobuf, grpc-js and the inproc echo.
   - In blok-rs `c64`, that work is spread over the tokio worker threads.
2. **Copying the input string.** blok-rs clones the referenced `P`-byte
   string into every step's inputs (an allocation and a memcpy), because Rust
   ownership requires it. JS strings are immutable, so ts-min shares the
   string and does not copy it.
   - Objects and arrays would still be deep-copied with `structuredClone`, so
     a node can never change another step's data. echo-K never copies one.
   - The run input is likewise a new object that shares the same string, built
     before the timer starts.
3. **Native nodes are async functions.** A node returns a Promise and the
   engine awaits it. So each step costs at least one microtask turn, even
   though `echo` is synchronous. blok-rs polls its boxed future, which is
   already ready, in place.
4. **Memory.** ts-min runs on V8's garbage-collected heap with default
   settings; blok-rs uses mimalloc.
   - GC pauses that happen during a run count in its latency, and no GC is
     forced between cells.
   - The RSS includes Node's type stripper, about 30 MB on the bench machine
     (bare node: 42 MB; after importing one `.ts` file: 74 MB).
     grpc-js and proto-loader add about 28 MB more. A core shipped as compiled
     `.js` would not load the type stripper.
5. **gRPC stack.** ts-min uses grpc-js on `node:http2`, with a protobufjs
   reflection codec that proto-loader builds from `runtime.proto` at startup.
   blok-rs uses tonic and hyper, with code that prost generates.
   - The proto-loader options are Blok's own (from `GrpcCodec`).
   - `grpc.enable_retries` and `grpc.enable_http_proxy` are set to 0, because
     tonic has neither feature.
   - Everything else uses grpc-js defaults. grpc-js always sets
     TCP_NODELAY.
   - The HTTP/2 request headers differ only because the client libraries
     differ. grpc-js adds `grpc-accept-encoding` and `accept-encoding`, writes
     `grpc-timeout` in ms where tonic writes µs, and sends its own
     `user-agent`.
6. **Decoding the response.** ts-min decodes the `data` buffer to a string,
   then parses it with `JSON.parse`. blok-rs parses the bytes directly with
   `serde_json::from_slice`.
7. **Key order.** serde_json's default map sorts keys, while JS keeps document
   order. A resolved inputs object with more than one key could therefore
   serialize in a different order. This cannot happen in echo-K, which has one
   key.
8. **Edge cases in the parser.**
   - A `$ref` path segment written as `1.0` is accepted as index 1, because
     `JSON.parse` cannot tell `1.0` from `1`. blok-rs rejects it.
   - A native node that throws something other than a `NodeError` becomes a
     `NODE_EXCEPTION` node error. In Rust that would be a panic.
9. **Output and CLI.**
   - The JSON report is indented with tabs, to match the repo's Biome format;
     blok-rs uses 2 spaces. JSON writes numbers like `12099` without the `.0`.
   - There are no `run` or `gen-echo` subcommands.
   - The embed scenarios (`embed-python`, `embed-js`) belong to blok-rs only.
10. **Timer.** ts-min times runs with `process.hrtime.bigint()`. A
    back-to-back pair costs about 40 ns, and that cost is inside every sample.

`notes` in the result JSON repeats the points that change what a number
means.
