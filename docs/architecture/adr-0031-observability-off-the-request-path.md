# ADR 0031: Observability for a payment gateway — every signal, off the request path

- Status: Accepted (the wiring into `blokctl serve` and the engine-side pieces are listed under
  "Changes in other files")
- Date: 2026-12-13
- Scope: `blok-server` (`metrics.rs`, `telemetry.rs`, `trace_context.rs`, `otlp.rs`, `health.rs`),
  `blok-store-sql` (`trace.rs`), `blok-cli` (`obs.rs`, `obs/wire.rs`, `obs_templates.rs`, `monitor.rs`)

## Context

A payment gateway on BLOK 3 needs every run, step, error and retry visible and alertable. Nothing may
be lost, doubled or hidden, and the cost per request has to stay near zero. What existed at
`ff4a70d4`:

| Piece | What it did | What it lacked |
|---|---|---|
| `/metrics` (`metrics.rs`) | runs by workflow and `ok`/`error`, a run latency histogram (10 buckets), node calls and errors by code | error code on runs; suspended runs (a `wait`) counted as errors; no step histograms, retries, durable runs, journal lag, `ctx.sql`, pool, trace writer or workers |
| OTLP (`telemetry.rs`) | a span sink posting OTLP JSON | each span got its own random trace, with no run id: a run was never one trace; no incoming `traceparent` |
| Logs (`JsonLogger`) | NDJSON on stderr | no `trace_id` or `run_id` |
| Run history (`trace.rs`) | batched writes off the request path, drops rows past 50,000 queued | drops and failed writes only went to stderr; a write whose connection could not be taken lost its rows silently |
| `/health` | `{"status":"ok"}` | no readiness: the database or the workers being down did not show |
| `blokctl obs` | alert rules (error rate, p95) and a 5-panel dashboard | nothing on retries, stuck runs, journal lag, saturation or lost telemetry |
| `blokctl monitor` | `/health`, Studio API, a few `/metrics` lines | readiness and the durable signals |

## Decision

### 1. Two kinds of metrics: recorded from spans, and read at scrape time

The engine already records one `Span` per step and one per workflow (`SpanLayer`). The registry is a
`SpanSink`: per span it takes one short lock and updates a few maps. Everything that is state
rather than an event is read by a **collector** when Prometheus scrapes, so it costs the request
nothing: the durable journal (one `GROUP BY` over the unfinished runs, which the partial index
`blok_runs_claimable` covers), the trace writer's atomics, the Postgres pool, the OTLP exporter's
counters. A collector that takes over 2 s is left out of that scrape and counted
(`blok_metrics_collectors_timed_out`), so a slow database cannot hang `/metrics`.

| Family | Type | Labels | From |
|---|---|---|---|
| `blok_workflow_runs_total` | counter | workflow, status (`ok`, `error`, `suspended`), code | spans |
| `blok_workflow_duration_ms` | histogram | workflow | spans |
| `blok_step_duration_ms` | histogram | workflow, step, node | spans |
| `blok_step_retries_total` | counter | workflow, step, node | spans (`attempts - 1`) |
| `blok_node_calls_total`, `blok_node_errors_total` | counter | node, status / code | spans |
| `blok_sql_duration_ms` | histogram | op (`run`, `read`), status | `MeteredSqlGateway` |
| `blok_http_requests_in_flight` | gauge | — | HTTP middleware |
| `blok_durable_runs`, `_due`, `_orphaned`, `_retrying` | gauge | workflow, status | journal |
| `blok_durable_run_oldest_age_seconds` | gauge | workflow, status | journal |
| `blok_durable_run_due_lag_seconds` | gauge | workflow, status | journal |
| `blok_journal_up` | gauge | — | journal query succeeded |
| `blok_trace_writer_queued`, `_rows_{written,dropped,failed}_total` | gauge, counters | — | trace writer |
| `blok_db_pool_connections{state}`, `blok_db_pool_max_connections` | gauge | state | Postgres pool |
| `blok_otlp_spans_{exported,dropped,failed}_total` | counter | — | OTLP exporter |

Rules:

- **Suspended is not failed.** A run that stops at a `wait` ends its execution with
  `workflow_suspended`; it is counted as `status="suspended"`, so error-rate alerts do not fire on
  every payment waiting for its PSP webhook. A durable run counts once per execution (its first and
  each resume).
- **The code is a label.** `card_declined` and `psp_timeout` are both `status="error"`; alerts can
  exclude business codes with `code!~"..."`. A run that succeeded has no `code` label: an empty
  label is no label in Prometheus, so the renderer leaves it out.
- **Steps, not items.** `charge[3]` (a `forEach` item) is recorded as step `charge`. A family keeps
  at most 2,000 label sets; past that, new ones count under `__other__`.
- **Buckets** (ms): 1, 2.5, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000, 10000, 30000: fine
  under 100 ms for p99 of fast steps, wide enough for a PSP call that hangs 30 s.
- **Due, orphaned, lag.** A run is *due* when its `next_at_ms` has passed and no live lease holds
  it; *orphaned* when a process holds it but its lease ran out (it crashed or hangs); the *lag* is
  how long the oldest due run has waited for a claimer. Lag above a minute means no process with
  `--workers` is claiming.
- **Nothing lost silently.** Run-history rows dropped by a full queue or lost with a failed write
  (including when no connection could be taken, which used to lose them without a trace) are
  counters, and so are OTLP spans that never reached the collector.

### 2. A run is one trace

`trace_context.rs` implements W3C Trace Context with `std` only:

- **Trace id.** The incoming request's `traceparent` trace id when it carries a valid one;
  otherwise one derived from the run id (`run_trace_id`, FNV-1a, 128 bits). Deriving it means a
  durable run resumed by another process, or a log line that only knows the run id, lands in the
  same trace with nothing stored.
- **Spans.** Each execution of the run is a span (`segment_span_id(run_id, started_at_ms)`), the
  child of the incoming span when there is one. Each step is a span under it
  (`step_span_id(run_id, workflow, key, node, ended_at_ms)`), named by its step key, with
  `blok.run_id`, `blok.workflow`, `blok.step`, `blok.node`, `blok.attempts` and `blok.error.code`.
  Status is OK, ERROR with the code, or UNSET for a suspended execution.
- **Capture.** `observe_request` (axum middleware) parses `traceparent` and keeps it in a task-local
  for the request. The engine runs the workflow inline in that task and saves its run history there
  too, so the exporter and the logger read it without any new parameter. `with_trace(ctx, fut)`
  does the same for a queue job that carried a `traceparent`.
- **Export.** `OtlpTraceStore` wraps the run history (`TraceStore`): the engine saves a finished run
  and then its spans, so every span arrives with its run id. On the request path a save pushes the
  row onto a bounded queue (16,384) under a short lock and wakes nothing: the first row into an
  empty queue schedules one export a second later, and a full batch of 512 goes at once. The export
  encodes the rows and POSTs them to `{endpoint}/v1/traces`. A first version woke an exporter task
  on every row (a channel `send` and a timer per span); that cost about 20 µs of CPU per span,
  close to 17% of a request (see Measurements). `flush()` (called on shutdown) sends what is
  queued first.
  Every run is exported, whatever the incoming sampled flag: for payments the trace is the record.

### 3. Logs

`JsonLogger` writes one JSON line per event to stderr with `trace_id` when the request came with a
`traceparent`. `run_id` (and the trace id of runs without an incoming context) needs the engine to
expose the current run; see "Changes in other files".

### 4. `/health` and `/ready`

`/health` stays the liveness probe: the process answers. `/ready` (`health.rs`) runs every check at
once, each within 2 s: `database` (`SELECT 1` on the durable store) and `workers` (a live worker for
each polyglot language, warmed in its own task so a probe that times out never cancels a boot;
Node.js, Bun and Python pools are not checked yet, because `LocalWorkerPool` exposes no probe). It
answers `200 {"status":"ready"}` or `503` with each check's verdict, and `503 {"status":"draining"}`
once `Readiness::drain()` is called, so a load balancer stops sending before a graceful shutdown.
Checks can be replaced after the route is mounted (`blokctl dev` reloads its workers).

### 5. Alerts and dashboard (`blokctl obs add alerting|dashboards`)

Fifteen rules in four groups: runs (error rate over 2% with at least 3 errors, workflow p99 over
2 s, step p99 over 5 s, step retries), durable (journal down, journal lag over 60 s, orphaned runs,
a run `running` for over 15 min, runs retrying for 15 min), capacity (target down, Postgres pool
over 90% busy, `ctx.sql` p99 over 250 ms) and telemetry (run history lost, trace writer backlog,
OTLP spans lost). The dashboard has 16 panels: rate, error rate, p99, waiting runs, journal lag and
orphaned runs at the top; outcomes, errors by code, p50/p95/p99, step p99, retries, node errors,
durable runs, oldest run, `ctx.sql` and pool, and the telemetry pipeline below. A test checks that
every metric the rules and the dashboard query is one the server emits.

### 6. Wiring

`blokctl obs`'s runtime side is `commands/obs/wire.rs`: `Observability::from_project` builds the
registry, span sink and logger from `blok.json`; `trace_store`, `sql_gateway`, `watch_database`,
`watch_workers` and `mount` (route `/ready` and the middleware) are each one call for `serve` and
`dev`.

## Changes in other files

- `crates/blok-cli/src/commands/dev.rs`: the patch `dev-rs-wiring.patch` (replaces
  `build_opt_in_observability`; wraps the trace store and the SQL gateway; watches the database and
  the workers; mounts `/ready` and the middleware). On SIGTERM, call `readiness.drain()` and wait a
  few seconds before closing the listener. After it lands, delete `OtlpSpanSink` and
  `build_otlp_payload` from `telemetry.rs`.
- `crates/blok-server/src/app.rs`: add `"/ready"` to `is_reserved_path`, so a workflow cannot bind it
  (axum panics on overlapping routes when `/ready` is merged).
- Engine (`blok-engine`): move `trace_context.rs` there verbatim (it is `std` only) with the
  `INCOMING` task-local, and scope the current run (`run_id` and its segment context) around each
  top-level execution; give `NodeContext` a `traceparent` (the segment's header). `JsonLogger` then
  adds `run_id` and `trace_id` to every line written during a run.
- Worker shims: pass `ctx.traceparent` to handlers (request line `ctx`), and write `console.log` /
  `print` as JSON lines carrying the current request's run id and trace id (AsyncLocalStorage in
  Node.js and Bun, `contextvars` in Python). Expose pool stats per language (workers, busy,
  capacity, waiters, restarts) for `blok_worker_pool_*` gauges, and a probe on `LocalWorkerPool`
  (a live worker per runtime) so `/ready` covers Node.js, Bun and Python as it covers the polyglot
  languages.
- `blok-store-sql` `store.rs`: time `pool.acquire()` in `conn()` into a wait histogram
  (`blok_db_pool_wait_ms`); `blok_sql_duration_ms` includes the wait today.
- Journal: keep the incoming `traceparent` with a durable run, so its resumes stay in the caller's
  trace (today they land in the run's own derived trace).

## Consequences

- One lock per span on the request path; the rest happens at scrape time or in background tasks.
- Series stay bounded (2,000 label sets per family), at the price of `__other__` for a workflow that
  builds step keys from data.
- A run's trace is derivable from its run id, so Studio, logs and Tempo meet on the run id.
- Until the engine change lands, nodes do not receive `traceparent` from the host; a workflow can
  pass `${request.headers.traceparent}` into a node's input meanwhile.

## Measurements

Method: `blokctl serve` (Linux release build) runs in the production image with 2 CPUs and a SQLite
journal. k6 posts `/pay` (two Node.js steps) at a constant 400 requests a second for 20 s after a
5 s warm-up, from a container in the server's network namespace. CPU per request is the server
container's cgroup `usage_usec` over the measured window divided by the requests served. "Off" has
no `observability` modules. "On" has `metrics`, `tracing` and `logging`, an OTLP sink in the same
namespace, and a `/metrics` scrape every 5 s. Rounds alternate off and on, three of each; the table
gives medians.

| | CPU per request | p50 | p99 |
|---|---|---|---|
| off | (pending) | | |
| on | (pending) | | |
