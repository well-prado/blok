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
| `blok_sql_duration_ms` | histogram | op (`run`, `read`, `tx`, `commit`), status | `MeteredSqlGateway` |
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
  writes each span's JSON straight into the batch's body and POSTs it to `{endpoint}/v1/traces`. A
  first version built a `serde_json::Value` tree per span: about 60 allocations a span, 15% of a
  request's CPU (see Measurements). `flush()` (called on shutdown) sends what is queued first.
  Every run is exported, whatever the incoming sampled flag: for payments the trace is the record.
  Since CORE-2 `OTEL_TRACES_SAMPLER` can export a share (addendum below).

### 3. Logs

`JsonLogger` writes one JSON line per event to stderr with `trace_id` when the request came with a
`traceparent`. `run_id` (and the trace id of runs without an incoming context) needs the engine to
expose the current run; see "Changes in other files".

### 4. `/health` and `/ready`

`/health` stays the liveness probe: the process answers. `/ready` (`health.rs`) runs every check at
once, each within 2 s: `database` (`SELECT 1` on the durable store) and `workers` (a live worker for
each polyglot language, warmed in its own task so a probe that times out never cancels a boot) and
`interpreters` (the same for each of Node.js, Bun and Python that a handler of the project uses). It
answers `200 {"status":"ready"}` or `503` with each check's verdict, and `503 {"status":"draining"}`
once `Readiness::drain()` is called; `serve` calls it on the first SIGTERM, so a load balancer stops
sending while in-flight requests finish. Checks can be replaced after the route is mounted
(`blokctl dev` reloads its workers). `/ready` is answered by a middleware in front of the routes
(`with_ready`), not a route: a workflow bound at `/ready` neither collides with it (axum panics on
overlapping routes) nor hides it.

### 5. Alerts and dashboard (`blokctl obs add alerting|dashboards`)

Fifteen rules in four groups: runs (error rate over 2% with at least 3 errors, workflow p99 over
2 s, step p99 over 5 s, step retries), durable (journal down, journal lag over 60 s, orphaned runs,
a run `running` for over 15 min, runs retrying for 15 min), capacity (target down, Postgres pool
over 90% busy, `ctx.sql` p99 over 250 ms) and telemetry (run history lost, trace writer backlog,
OTLP spans lost). The dashboard has 16 panels: rate, error rate, p99, waiting runs, journal lag and
orphaned runs at the top; outcomes, errors by code, p50/p95/p99, step p99, retries, node errors,
durable runs, oldest run, `ctx.sql` and pool, and the telemetry pipeline below. A test checks that
every metric the rules and the dashboard query is one the server emits.

**Addendum (CLOUD-16, ADR 0047 of BLOK Cloud).** `blokctl obs add alerting --backend blok
[--notify mail:<address>|notifications:<user id>|webhooks:<url>]...` writes the same fifteen rules
as `alerts/rules.json` (schema `schemas/v1/alert-rules.schema.json`) instead of Prometheus rules,
for BLOK to evaluate itself (crate `blok-alerting`: Prometheus' pending/firing/resolved state
machine with `for` and `keepFiringFor`, Alertmanager's silences and repeat interval). Each
notification starts a run of `workflows/alerts/notify@1`, which the command writes with one step
per target kind: `mail/send-template@1` (`@blok/mail`), `workflows/notifications/notify@1`
(`@blok/notifications`) and `webhooks/deliver@1` (`@blok/webhooks`), ejecting the blocks the app
lacks. Alert state and silences live in the project database (`blok_tsdb_alerts`,
`blok_tsdb_silences`, host migration 17). `--backend prometheus` stays the default.

### 6. Wiring

`blokctl obs`'s runtime side is `commands/obs/wire.rs`: `Observability::from_project` builds the
registry, span sink and logger from `blok.json`; `trace_store`, `sql_gateway`, `watch_database`,
`watch_workers` and `mount` (`/ready` and the middleware) are each one call for `serve` and `dev`.
The timed gateway forwards `begin`, so `transaction` blocks (ADR 0027) keep working with metrics on;
each list inside one is timed as `tx`, and its commit as `commit`. It forwards `store_addr` too, so
the engine still finds the journal's store under it and commits a `db` step's writes with its
journal row (ADR 0027 §4); any decorator of the database must forward both.

## Changes in other files

Done in this change: `dev.rs` builds `Observability` from the project (replacing
`build_opt_in_observability`), wraps the run history with the OTLP exporter and the `ctx.sql`
gateway with its timer, watches the database (not with `--memory`) and the polyglot workers, mounts
`/ready` and the middleware, and drains on SIGTERM. `trace.rs` writes a run row for spans whose run
row was lost (ADR 0029: retention ages spans by it). No new table is keyed by `run_id`, so
`retention::RUN_TABLES` is unchanged.

Still needed elsewhere:

- `telemetry.rs`: delete `OtlpSpanSink` and `build_otlp_payload` once nothing outside this repository
  uses them (`dev.rs` no longer does).
- Engine (`blok-engine`): move `trace_context.rs` there verbatim (it is `std` only) with the
  `INCOMING` task-local, and scope the current run (`run_id` and its segment context) around each
  top-level execution; give `NodeContext` a `traceparent` (the segment's header). `JsonLogger` then
  adds `run_id` and `trace_id` to every line written during a run. If the engine starts to redact
  secrets in spans (`redact.rs`), the exporter needs nothing more: it only reads span names, step
  keys, node ids, error codes and timings, never inputs or outputs.
- Worker shims: pass `ctx.traceparent` to handlers (request line `ctx`), and write `console.log` /
  `print` as JSON lines carrying the current request's run id and trace id (AsyncLocalStorage in
  Node.js and Bun, `contextvars` in Python). Expose pool stats per language (workers, busy,
  capacity, waiters, restarts) for `blok_worker_pool_*` gauges.
- `blok-store-sql` `store.rs`: time `pool.acquire()` in `conn()` into a wait histogram
  (`blok_db_pool_wait_ms`); `blok_sql_duration_ms` includes the wait today.
- Journal: keep the incoming `traceparent` with a durable run, so its resumes stay in the caller's
  trace (today they land in the run's own derived trace).
- Engine: write the trace run row when a run starts, if spans ever get saved before their run ends;
  today `persist_run` saves the run row before its spans, so the row above only covers a lost row.

## Consequences

- One lock per span on the request path; the rest happens at scrape time or in background tasks.
- Series stay bounded (2,000 label sets per family), at the price of `__other__` for a workflow that
  builds step keys from data.
- A run's trace is derivable from its run id, so Studio, logs and Tempo meet on the run id.
- Until the engine change lands, nodes do not receive `traceparent` from the host; a workflow can
  pass `${request.headers.traceparent}` into a node's input meanwhile.

## Measurements

Method. `blokctl serve` (Linux release build, the production image with Node.js 26, SQLite journal)
runs twice at once, 2 CPUs each: "off" has no `observability` modules; "on" has the modules named
below, an OTLP sink in its network namespace and a `/metrics` scrape every 5 s. Each gets k6 at a
constant 400 requests a second on `/pay` (two Node.js steps) for 30 s, in the same window, so the
host's load (eight sessions compiling on the same machine) hits both alike. CPU per request is the
server container's cgroup `usage_usec` (the server and its Node.js workers) over the window divided
by the requests served; "off" was 270 to 620 µs a request depending on that load. Each row gives
"on" over "off" per window: the median and the range. Running "off" and "on" one after the other
instead gave ±30% between windows of the same mode, more than the effect being measured.

| On | Exporter | Windows | Median | Range |
|---|---|---|---|---|
| `metrics` | — | 3 | +0.1% | −0.5% to +0.9% |
| `tracing` | `serde_json::Value` per span, a task wake-up per row | 3 | +17.4% | +15.8% to +18.1% |
| `tracing` | `Value` per span, batched queue | 3 | +13.2% | +12.7% to +14.9% |
| `tracing` | collector port closed (encode only) | 3 | +13.3% | +13.1% to +14.5% |
| `tracing` | hand-written JSON, batched queue | 7 | +2.4% | +0.3% to +4.9% |
| `logging` | — | 4 | 0.0% | −1.0% to +0.6% |
| `metrics`, `tracing`, `logging` | `Value` per span | 5 | +14.5% | +13.1% to +17.1% |
| `metrics`, `tracing`, `logging` | hand-written JSON, batched queue | 11 | +3.8% | +2.2% to +9.4% |

The closed-port row located the cost: delivery was free, building a `Value` tree per span (about 60
allocations) was not. Three windows of each, alternated one by one (everything, tracing,
everything, ...), gave +3.8% to +4.7% with everything on and +3.3% to +4.9% with tracing alone: what
remains is the exporter, and metrics and logging stay within noise. So the 3% target holds without
`tracing` and does not hold with it: about 15 µs a request (median +2.4% alone, +3.8% with
everything), more on a busy host (the +9.4% window ran with p99 at 12 ms for both servers). Where
those microseconds go is not located yet; a profile of the `on` server is the next step, and
exporting only the traces the caller marks sampled (the `traceparent` flag) or a sampling ratio
would cut the cost in proportion. p99 moved by under 0.3 ms in every window with the hand-written
exporter.

## Addendum (2026-12-21): the app as its own backend (CLOUD-200)

"Points outside" stays the default. `blokctl obs add metrics|logging|alerting --backend blok`
(`observability.metricsBackend`, `loggingBackend` in `blok.json`) makes the process that serves the
app also keep its telemetry, with the stores BLOK Cloud ADRs 0047 and 0048 designed.

- **Same source, off the request path.** The metrics store reads the text `/metrics` answers, every
  15 s, on the blocking pool. A log line is put in a queue of 10,000 after it went to stderr and one
  thread writes it; a full queue drops the line from the store and counts it, never waits.
- **Files, one owner.** `.blok/observability/{metrics,logs}`, each under a file lock. The stores open
  after boot, so replaying a log delays no `/ready`, and a second process on the folder answers 503
  to queries until the first ends.
- **Not in the project database.** Series and lines would be most of its writes, and an app must
  serve when its telemetry cannot be written. Alert state and silences are there: they are few, and
  another replica must carry on from them.
- **One evaluator.** The alert loop holds the lease `alerting/evaluator` for 30 s and renews it each
  pass. It evaluates on its own replica's metrics, so with several replicas a rule sees the traffic
  of one. A shared store for all of an app's replicas is the platform's, not the process'.
- **Delivery is a run.** A notification is a durable run of the notify workflow with the
  notification's id, so its retries, its trace and its failure are the ones every run has.

## Addendum: the app's own gauges (CORE-7, December 2026)

`blok.json` `"observability": { "metrics": [{ "name": "payments_unknown", "query":
"ops/unknown-payments", "help": ".." }] }` makes a gauge of `queries/ops/unknown-payments.sql`. It is one
more collector: each scrape runs the queries on the read-only side of the project database, off the request
path. The column `value` is the gauge and every other column a label; a query takes no parameters, gives at
most 100 series and has 1.5 s. One that fails is left out of the scrape, logged when it starts failing, and
shows as `blok_app_metric_up{metric=".."} 0`. Every replica exports the same numbers: aggregate them with
`max`, never `sum`. `blokctl check` and the boot refuse an unknown query, a parameter, a repeated name and a
name starting with `blok_`.

## Addendum: trace sampling (CORE-2, December 2026)

`OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG` choose which runs are exported, with the standard
names: `always_on` (still the default: every run), `always_off` and `traceidratio`, alone or as
`parentbased_*`. The choice is made in the exporter's own task when the run is over, not when it starts, so
three kinds of run always leave whole, whatever the ratio: one that failed, one with a step that failed or
needed a second attempt, and one whose caller marked its trace sampled. The ratio is taken on the trace id,
so every execution of a run that waits or resumes gets the same answer. A run left out is held with its
steps, among the last 256, until a step of it shows a retry. Studio's own rows are not sampled. An unknown
sampler or a ratio outside 0 to 1 is reported at boot and exports every run.
