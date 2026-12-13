# ADR 0024: One tree per crossing — a step's payload is parsed once and written once

- Status: Proposed
- Date: 2026-12-12
- Scope: Blok 3 Rust core (`blok-domain`, `blok-engine`, `blok-triggers`, `blok-store-sql`), the Rust worker
  shim, docs

## Context

Laravel Rust's Chirper benchmark (its k6 script, without the gzip check) against BLOK at `105c0f06`: both
apps in Docker with 1 vCPU and 4 GiB, one Postgres 15 with 2 vCPUs, k6 with 2 vCPUs, the same 10 authors and
200 chirps. CPU per request is the container's cgroup CPU over the OK requests, at a fixed 600 req/s for 30 s:

| Route | Response | SQL calls | BLOK server | BLOK worker | BLOK total | Laravel Rust |
|---|---|---|---|---|---|---|
| `ping` (returns `{}`) | 2 B | 0 | 0.136 ms | 0.011 ms | 0.147 ms | — |
| `detail` (one chirp) | 250 B | 2 | 0.301 ms | 0.033 ms | 0.336 ms | 0.324 ms |
| `static` (the feed page, built without SQL) | 13,015 B | 0 | 0.407 ms | 0.260 ms | 0.667 ms | — |
| `feed` (50 chirps with authors) | 13,015 B | 3 | 0.459 ms | 0.238 ms | 0.698 ms | 0.339 ms |

Runs vary by 15–20%. One CPU saturates near 1 / (CPU per request): the feed's 0.698 ms predicts ~1,430 req/s
and BLOK saturates near 1,450; Laravel's 0.339 ms predicts ~2,950 and it saturates near 3,000.

What this says:

- With a small response BLOK costs what Laravel costs, SQL through the worker included (`detail`).
- The gap is the payload: 13 KB cost 0.52 ms more than 2 B (`static` − `ping`), 0.27 ms on the server and
  0.25 ms in the worker, with or without SQL. The 13 KB page is a common shape (a list endpoint).

Each pass over that one page, alone (native, one core):

| Pass | µs |
|---|---|
| parse bytes into a `Value` tree | 31.3 |
| scan the bytes, build nothing | 9.1 |
| clone the tree, then drop it | 15.7 |
| validate against the contract | 1.7 |
| normalize whole floats | 1.2 |
| serialize the tree | 8.2 |
| parse into typed structs / serialize them | 16.8 / 7.1 |

The server's request path on `static` (sampling profiler): parsing the worker's output 26%, serializing the
HTTP body 20%, copying the output for `prev` 11%, dropping the two trees 8%, frame copies about 8%.

The passes a step's payload takes today:

- **Worker → server:** the line is read, `split_off` copies it, `String::from_utf8` checks it, `from_str`
  builds tree 1; it is normalized and validated; `scope.set(name, output.clone())` builds tree 2 for `prev`;
  axum's `Json` serializes the result into a `BytesMut` that starts at 128 B and grows seven times for 13 KB;
  both trees are dropped. A parallel branch or a `forEach` item starts from `scope.child()`, a copy of every
  output the run holds.
- **Server → worker:** `serde_json::to_value(&request)` copies the input into a new tree, `to_string` writes
  it out. A `ctx.sql` answer: driver rows → `SqlResult` tree → `json!({ok, results})` copies it into another
  tree → `to_string`.
- **In the Rust worker:** the request is parsed, `input.clone()` copies the input out of it; `sql()` parses the
  reply and `.clone()`s the results out of it; the handler builds its output as a tree of `Value`s and the
  shim serializes it.

The rule this ADR sets: **a payload is parsed once and written once on each side of a crossing; nothing in
between copies it.** On the server that is one parse, one validation and one write: about 41 µs of the
~90 µs it costs today for this page.

## Options

1. **A binary format (MessagePack, CBOR) instead of JSON.** Rejected: the cost is building and copying trees,
   not reading text (a scan is 9 µs, a parse 31 µs, and the tree is the same either way), and each of the 13
   shims would need a codec.
2. **Run Rust nodes in the server from a dynamic library.** Rejected: Rust has no stable ABI, so passing a
   `Value` to a library built by another compiler is undefined behavior, and a C ABI with JSON bytes keeps
   both encodings.
3. **WASM components in the server process.** Rejected for this cost: input and output are still copied and
   encoded across the boundary.
4. **Compile the project's Rust nodes into the server** (as Laravel Rust does, and as the `blok` crate's
   `#[node]` already does for an embedding binary). Removes both encodings, for Rust nodes only, and changes
   deployment and the dev reload. Not decided here.
5. **A faster JSON parser** (`simd-json`, `sonic-rs`). A new dependency for the parse alone; after this ADR the
   parse is the one pass left, so it is weighed with Phase 4.
6. **One tree per crossing, in phases, each measured.** Chosen.

## Decision

Four phases, one commit each. A phase ships only if its measurement moves; the wire protocol, the contracts
and what every route returns stay byte for byte as they are.

### Phase 1: the server keeps one tree (every language)

1. **Scope entries are shared.** `Scope` holds `Arc<Value>`: the step's name and `prev` point at one tree, and
   `child()` (parallel branches, `forEach` items) shares the parent's outputs instead of copying them; a
   branch's outputs are moved back, not cloned. `Scope::set(key, Value)` and `get_root(key) -> Option<&Value>`
   keep their signatures, so expressions, conditions and the checker do not change. The run's output is moved
   out after the scope is dropped, so it is not copied when nothing else holds it.
2. **Frames are parsed where they were read.** `serde_json::from_slice` on the bytes after the frame marker,
   in a buffer the worker keeps: no `split_off`, no `String`. Invalid UTF-8 is still an error.
3. **Requests and answers are written once.** `serde_json::to_writer` into a write buffer the worker keeps, a
   newline, one `write_all`: no `to_value` copy of the input, no `to_string`. The bytes on the pipe are the
   same.
4. **HTTP bodies are serialized once into a `Vec`** (`serde_json::to_vec`), not through `Json`'s 128-byte
   buffer.

### Phase 2: Rust nodes decode and encode their own types (Rust worker shim)

1. The shim decodes the input straight from the request line (`RawValue`), and moves the results out of a
   `sql()` answer (`take`, not `clone`).
2. A Rust handler may take and return any serde type:

   ```rust
   #[derive(Deserialize)]
   struct Query { page: Option<String> }

   pub fn execute(input: Query, _ctx: Value) -> Result<Page, NodeError> { .. }
   ```

   One generic adapter, `handler(execute)`, over `fn(I, Value) -> Result<O, NodeError>` with
   `I: DeserializeOwned` and `O: Serialize`; each handler's module calls it (`blok_handler()`), where the
   handler's private types are visible. `Value` is both, so every existing
   `fn(Value, Value) -> Result<Value, NodeError>` compiles unchanged. The generated worker depends on `serde`
   (with `derive`), and handlers see `Deserialize` and `Serialize` through `crate::blok::*`.
3. `sql_rows::<T>(query, params) -> Result<Vec<T>, NodeError>` decodes one statement's rows straight into
   `T`; a row that does not fit `T` fails with `sql_error`.

The contract file stays the source of truth: the server validates the output as it does now, so a struct that
drifts from the contract fails with `invalid_output` (closed contracts). The scaffold stays on `Value`; ADR
0019, `AGENTS.md` and the agent docs show the typed form.

### Phase 3: rows go to the worker as JSON once (server, every language)

`SqlGateway` gains `run_json` and `read_json`: they write the answer's `results` array into a byte buffer.
The SQL store writes each cell straight from the driver's row; the default implementation serializes
`run`/`read`, so the memory store and test gateways need nothing. The lending layer routes `run_json` to
`read_json` for a `db.read` node, as it does for `run`. In-process callers (blocks) keep `run` and `read`.
A differential test holds the two paths together: for every column type, on SQLite and on Postgres,
`run_json` writes exactly what serializing `run` writes.

### Phase 4: validated pass-through (gated, not decided)

After Phases 1–3, the server's pass over a worker's output is one parse, one validation, one write and one
drop: about 47 µs for this page. Keeping the worker's bytes, checking them against the contract with a scan
that builds nothing (~9 µs plus the checks), parsing them only when an expression reads into them, and
writing them as the HTTP body would save about 36 µs of it. It costs a second validator that must agree with
the first on every input (a differential test), raw text in the scope, the journal and the run's result, and
a tree fallback for defaults and whole floats. It is decided with the numbers from Phases 1–3, against
Option 5.

## Test plan

The environment of the `105c0f06` benchmark: Docker, each app with 1 vCPU and 4 GiB, Postgres 15 with 2
vCPUs, k6 with 2 vCPUs on the same network, a fresh database from the same seed for every run.

1. **Correctness first.** After each phase, every route's response is byte-identical to `105c0f06`: `ping`,
   `static`, feed pages 1–5, chirps 1–200 and a missing one. The full local CI (8 gates, Postgres included),
   the 313-case conformance suite on Node, Bun and Python, and the 10 compiled workers pass.
2. **New regression tests.**
   - Scope: a step's name and `prev` are one tree (`Arc::ptr_eq`); a child scope shares its parent's
     outputs; outputs of a parallel are visible after it; the run's output is unchanged.
   - Worker protocol: a frame after user output on the same line, a 13 KB frame and a 1 MiB frame parse;
     invalid UTF-8 fails as it does now.
   - Rust shim: a typed handler and a `Value` handler in one worker; `sql_rows::<T>` decodes; a struct that
     drifts from its contract fails `invalid_output`.
   - Gateway: the differential test of Phase 3.
   - HTTP: the body's bytes equal what `Json` wrote.
3. **CPU per request**, the measure that does not depend on the client: each route at a fixed 600 req/s for
   30 s; three runs, BLOK and Laravel interleaved; the median and the range. After every phase.
4. **Capacity:** the blog's k6 mix at fixed rates from 1,200 to 3,000 req/s in steps of 300, 30 s each, three
   runs: OK/s, p50/p95/p99, failures, dropped iterations, and the highest rate with p95 under 10 ms and no
   failures.
5. **Collapse point:** a ramp from 1 to 3,000 req/s over 3 minutes, both apps.
6. **More than one CPU:** the native host (10 CPUs, `ab -c 32`), to check the gains hold when the server is
   not the only process on its CPU.

**Targets for the feed on 1 vCPU:** CPU per request at most 0.45 ms (from 0.70; Laravel 0.34); p95 under
10 ms up to at least 2,000 req/s (from ~1,200; Laravel ~2,500); `detail` no worse.

## Consequences

- Every language gains Phases 1 and 3; Rust nodes also gain Phase 2. JavaScript and Python already decode
  into their own objects with native parsers.
- `Scope` changes its storage, not its interface; `Arc<Value>` is `Send + Sync`, so nothing else moves.
- The wire protocol, the 13 shims' framing and the contracts do not change. A Rust node may now declare typed
  input and output; the old signature keeps working.
- One more gateway pair (`run_json`, `read_json`), with a default.

## Not decided here

- Phase 4, and a faster JSON parser.
- Compiling Rust nodes into the server (Option 4).
- The trace writer's one INSERT per row. The macOS profile put it at 30% of the server's CPU; on Linux it was
  within the noise. It is measured on its own. Since done: a batch writes its runs in one statement and
  its spans in another. With Postgres 0.5 ms away, 30 s at 500 req/s left 8% of the runs written at the
  end, and all of them after, at 3% less CPU a request.
