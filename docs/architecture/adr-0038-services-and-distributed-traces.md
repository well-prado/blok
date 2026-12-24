# ADR 0038: A project of services, one trace across them

- Status: Accepted
- Date: 2026-12-19
- Scope: `blok-engine` (`trace_context.rs`, `context.rs`, `layers.rs`, `engine.rs`,
  `nodes/request.rs`), `blok-server` (`telemetry.rs`, `lib.rs`), `blok-triggers`
  (`local_worker/protocol.rs`), `blok-cli` (`project.rs`, `commands/services.rs`, `workflow.rs`,
  `cloud.rs`, `cloud_api.rs`, `obs/wire.rs`, `engine_loader.rs`)
- Plane: BLOK-66, BLOK-67 (station 8 of the node catalog plan); BLOK Cloud side: CLOUD-110, CLOUD-111

## Context

ADR 0031 made a run one trace and honored an incoming `traceparent`, but nothing left a run with
one: `http/request@1` sent no `traceparent` and handlers never saw the run's context ("Changes in
other files" there). A system split in two BLOK apps (an `api` in front of `payments`) showed up as
two unrelated traces, and each app had to be given the other's address by hand. The tracing module
was only switched on by `blok.json`, so a platform could not trace the apps it runs.

## Decision

### 1. The run's context reaches every step

`trace_context.rs` moves from `blok-server` to `blok-engine` unchanged (it is `std` plus a tokio
task-local); `blok-server` re-exports it, so `blok_server::trace_context` and `incoming_trace` /
`with_trace` keep their paths. Next to `INCOMING` (the request's `traceparent`) it keeps `SEGMENT`:
the execution of the run this task is executing, set by the engine around a top-level run
(`dispatch_traced`, or an untraced top-level call that has a run id or an incoming context).

`NodeContext::traceparent` is that segment's header, `00-<trace>-<segment span>-01`, the same ids
the OTLP exporter writes for the run's execution span (`TraceContext::for_segment` with the run id
and `started_at_ms` of the `TraceRun`). Local workers get it as `ctx.traceparent` (Node.js, Bun,
Python and every polyglot shim pass the request's `ctx` through).

The parent of a call is the run's execution span, not the calling step's span: a step's span id
is derived from when it ended (ADR 0031 §2), which is not known while it runs. The service called
therefore appears beside the calling step, under the same execution, in the same trace.

### 2. `http/request@1` sends it, and calls services by name

- Every request carries `traceparent` from `NodeContext::traceparent`, unless the flow's `headers`
  already set one (case ignored).
- `"service": "payments"` with `"path": "/charges"` replaces `url`. The base URL is looked up by
  `service_key` (`payments-api` -> `PAYMENTS_API`) in the engine's `services` map, which
  `blokctl dev` and `serve` build from every `BLOK_SERVICE_<KEY>_URL` in the process environment,
  over the `url` the service has in `blok.json` `services`.
- A step with neither `url` nor a known `service` fails with `http_unreachable`, not retryable:
  nothing left, and a retry changes nothing until the configuration does. No new error code: every
  route that maps `http/request@1`'s errors today stays complete.

### 3. `blok.json` `services`

```json
"services": {
  "api":      { "path": "services/api", "public": true },
  "payments": { "path": "services/payments", "port": 3001 },
  "psp":      { "url": "https://psp.example" }
}
```

A `path` is a folder inside the project holding a BLOK app of its own (its own `blok.json`,
`nodes/`, `workflows/`, migrations and database). A `url` names a service outside the project.
Names are lowercase letters, digits and `-`, start with a letter, at most 24 characters (so
`<app>-<service>` stays a valid container app name).

At a root whose `services` have paths:

- `blokctl check` checks the entries (name, folder inside the project, `blok.json` present), then
  each service in turn, and refuses an `http/request@1` step whose literal `service` is neither a
  sibling nor in the service's own `services`.
- `blokctl dev` runs one `blokctl dev` per service in its folder, on its `port` or the next free one
  from `--port`, each with `BLOK_SERVICE_<NAME>_URL` of every service and `OTEL_SERVICE_NAME`; with
  `observability.otlpEndpoint` in the root it also turns tracing on in each. Ctrl-C, SIGTERM or one
  service stopping stops them all.
- `blokctl cloud deploy` (signed in) deploys one app per service, `<app>-<service>`, each linked to
  its own folder of the repository, and sends `service: {group, name, public}` when it links the
  project. The panel runs the group side by side (CLOUD-110): only `public` services get an external
  ingress, and each gets `BLOK_SERVICE_<NAME>_URL` of its siblings. The group runs on Always-on (`--tier
  always-on`, else the deploy stops before anything is sent): Hibernate apps live in another
  environment, with no internal addresses. `--direct` refuses a project of services.

### 4. The platform turns observability on

`BLOK_OBSERVABILITY` (`metrics,tracing`) adds modules to those `blok.json` lists, and
`OTEL_SERVICE_NAME` names the service in exported spans and log lines (default: the project's
name). BLOK Cloud sets both, with `OTEL_EXPORTER_OTLP_ENDPOINT` pointing at its collector
(CLOUD-111), so every app is traced without touching its `blok.json`.

## Measurements

Two services under `blokctl dev` (`api` calling `payments` through `http/request@1`), each exporting
to one OTLP sink. With an incoming `traceparent` on `/checkout`, all four spans (`checkout` and its
step in `api`, `hello` and its step in `payments`) carry the caller's trace id; `payments`' run span
has `api`'s execution span as parent, and `api`'s has the caller's span. Without one, the trace is
`api`'s own derived trace and `payments` still lands under it. A Node.js handler in `payments` read
the same `traceparent` as `ctx.traceparent`.

## Consequences

- A system of BLOK services is one trace end to end, with nothing to wire in the flows.
- Durable runs resumed later still start a new execution span in the run's trace; the incoming
  context of the first execution is not kept in the journal yet (ADR 0031, still open).
- A service's own `blok.json` does not need to list its siblings; `blokctl check` at the root knows
  them, and a service checked alone knows only its own `services`.

## Addendum (2026-12-21): outside services in the trace (CLOUD-15)

A trace that leaves BLOK through a service that is not BLOK (an OpenTelemetry-instrumented HTTP
server between two BLOK services) now shows whole in Studio.

- **Ingest.** `blokctl dev` and `serve` take `POST /v1/traces` and `POST /__blok/otlp/v1/traces`
  (so `OTEL_EXPORTER_OTLP_ENDPOINT=https://<app>/__blok/otlp` works even when the app binds a route
  on `/v1/traces`, which then keeps it) in OTLP/HTTP **JSON**, gzip allowed. (Protobuf, logs and
  metrics: see the last addendum.) The routes are mounted with
  Studio and a trace store. In `dev` they are open, like Studio; under `serve` they sit behind the
  operator guard of `/metrics`: a bearer `BLOK_OTLP_INGEST_TOKEN` (kept out of handler workers'
  environment like `BLOK_METRICS_TOKEN`) or a token with the scope `blok:studio`, else 401/403.
  `BLOK_ORIGIN_SECRET` still applies: an exporter outside the edge goes through it.
- **Limits.** A body is at most 4 MiB after gzip (413 past it); a request keeps at most 1,000
  spans and reports the rest in OTLP's `partialSuccess.rejectedSpans`, as it does spans without a
  valid `traceId`/`spanId`; a span keeps at most 32 attributes, and names and values are cut to
  1 KiB. A store error answers 503, which exporters retry.
- **Storage.** Host migration 16 `outside_spans` (14 and 15 are taken by branches in flight)
  adds `blok_trace_runs.trace_id` and `parent_span_id` (the incoming `traceparent`'s span), with an
  index on `trace_id`, and the table `blok_trace_external_spans` keyed by `(trace_id, span_id)`: a
  span sent again is kept once. A resumed run keeps its first execution's trace. Retention deletes
  outside spans received before the retention age (30 days by default, ADR 0029), counted with
  traces. The `TraceStore` port gains `save_external_spans` / `external_spans(trace_id, limit)`
  and `TraceQuery::trace_id`; the memory store implements them too.
- **Studio.** `GET /__blok/api/runs/:id/spans` keeps `spans` and adds `trace`: `{ traceId, spans }`,
  every BLOK run of the trace (at most 50; `kind: "run"`, span id = its execution span) with its
  steps (`kind: "step"`) and the trace's outside spans (`kind: "external"`, `external: true`,
  `service` from `service.name`, at most 1,000), all named by the span ids the OTLP exporter writes
  (`otlp::step_ids`). The run view draws one tree by `parentSpanId` when the trace reaches past the
  run: an outside span under the BLOK step's execution that called it, a BLOK run it called under it.
- **Test.** `crates/blok-server/tests/outside_traces.rs`: route `/a` calls an outside server with
  `http/request@1`; it posts its own span to `/v1/traces` and calls `/b` with that span as parent;
  the spans endpoint of either run returns one connected tree of five spans.
- **Open.** The outside spans live in the app's own database; BLOK Cloud's `blok-logs` (its
  ADR 0048) may later keep them instead behind the same `TraceStore` port.

## Addendum (2026-12-24): protobuf, logs and metrics (BLOK-275)

The exporters of several languages send protobuf unless told otherwise, and a service has logs and
metrics too.

- **One reader, `crates/blok-otlp`.** The messages of opentelemetry-proto are derived with prost by hand
  (no `protoc` in the build) and serialize as OTLP's own JSON, so a protobuf request becomes the JSON one
  and everything after reads one shape. It does no I/O. `blok-logs`, which had messages of its own, uses it.
- **Two doors.** The host's ingest takes `/v1/traces`, `/v1/logs` and `/v1/metrics` for the app's operators, behind the same
  guard and limits; lines go to `blok-logs` and points to `blok-tsdb` when the app keeps them (`--backend blok`). A signal with no
  store is mounted under `/__blok/otlp` only and answers 501, which exporters do not retry. The node `otlp/decode@1` is for an app
  that takes its users' telemetry on a route of its own and stores it in its own tables.
- **Metrics become Prometheus series**, since that is what `blok-tsdb` holds: names, units and `job`/`instance` as Prometheus' own
  OTLP receiver writes them. Deltas and exponential histograms have no series there and are reported as rejected, never dropped in silence.
- **A small body cannot fill the memory.** Records carry a copy of their resource and a histogram point is a series per bucket, so
  the copies of one request stop at 32 MiB and its samples at 20,000.
- **Test.** `crates/blok-otlp/tests/fixtures` holds what the official JavaScript exporters (0.219.0) send for the same telemetry in
  both encodings, with the script that writes them; both must read the same.
