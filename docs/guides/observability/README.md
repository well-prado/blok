# Observability

Every signal is opt-in per project and stays off the request path
([ADR 0031](../../architecture/adr-0031-observability-off-the-request-path.md)): metrics are
counters in memory, traces and logs leave through a bounded queue, and a slow collector drops
telemetry (and counts what it dropped) rather than slowing a request.

```bash
blokctl obs list
blokctl obs add metrics      # GET /metrics (Prometheus)
blokctl obs add logging      # NDJSON logs on stderr with the request's trace_id
blokctl obs add tracing      # OTLP/HTTP: a run is one trace, a span per step
blokctl obs add alerting     # observability/alerts/blok-alerts.yml (needs metrics)
blokctl obs add dashboards   # Grafana dashboards (needs metrics)
blokctl obs add stack --tier lite|full   # a local Prometheus/Grafana/collector stack
```

Each command records the module in `blok.json` `"observability"`, which is all the
[example](example/) has besides one route:

```json
"observability": { "modules": ["alerting", "logging", "metrics", "tracing"], "otlpEndpoint": "http://127.0.0.1:4318" }
```

## Metrics

`GET /metrics` serves runs by workflow and outcome (`blok_workflow_runs_total`), run and step
latency histograms, retries, durable runs, journal lag, `ctx.sql` time, pool use and the trace
writer's own health, labelled with `service` (the app's name).

## Traces

With `tracing`, each run is one trace with a span per step, exported over OTLP/HTTP to
`OTEL_EXPORTER_OTLP_ENDPOINT` (or `blok.json` `otlpEndpoint`). An incoming W3C `traceparent` is
honoured, `http/request@1` forwards it, and a handler reads it as `ctx.traceparent`, so a call
across services of a project is one trace ([ADR 0038](../../architecture/adr-0038-services-and-distributed-traces.md)).

## Health

`/health` (liveness) and `/ready` (readiness) belong to the host, with or without these modules.
`blokctl monitor --host http://127.0.0.1:3000` is a live terminal view of `/health`, the runs and
`/metrics`; Studio (`/__blok`) shows every run's steps in dev.

## Keeping secrets out

Keys named `password`, `token`, `cardNumber` and the like are hidden from logs and the Studio run
API; add your own with `blok.json` `"redact": ["iban", "taxId"]`.

```bash
cd docs/guides/observability/example
blokctl check && blokctl dev
curl localhost:3000/hello && curl -s localhost:3000/metrics | grep blok_workflow_runs_total
```
