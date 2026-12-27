# Metrics, logs and alerts kept by the app

An app can keep its own observability, with no Prometheus, Loki or Alertmanager beside it
(CLOUD-200; [ADR 0031, addendum](../architecture/adr-0031-observability-off-the-request-path.md)):

```bash
blokctl obs add metrics --backend blok      # /metrics scraped by the app itself every 15 s into blok-tsdb
blokctl obs add logging --backend blok      # server and handler lines into blok-logs
blokctl obs add dashboards --backend blok   # dashboards/blok-overview.json, drawn by Studio
blokctl obs add alerting --backend blok --notify mail:oncall@example.com
blokctl serve --workers --studio
```

Each command writes its choice in `blok.json`; without `--backend` the modules work as before
(`/metrics` for a Prometheus, NDJSON on stderr), and those keep working with `--backend blok` too.

```json
{ "observability": { "modules": ["alerting", "logging", "metrics"], "metricsBackend": "blok", "loggingBackend": "blok" } }
```

## Example

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl obs add metrics --backend blok
blokctl obs add logging --backend blok
blokctl obs add alerting --backend blok
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:3000/health
```

Run the starter workflow once, then ask the app for its own numbers (the first scrape that counts
the run comes within 15 seconds) and its own lines:

```bash guide-test
curl -fsS -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ana"}'
for i in $(seq 40); do
  curl -fsS -G http://127.0.0.1:3000/__blok/api/metrics/query \
    --data-urlencode 'query=blok_workflow_runs_total{status="ok"}' > runs.json
  if jq -e '.data.result | length > 0' runs.json; then break; fi
  sleep 1
done
jq -e '.data.result[0].value[1] == "1"' runs.json
curl -fsS 'http://127.0.0.1:3000/__blok/api/logs/search?limit=5' | jq -e 'type == "object"'
curl -fsS http://127.0.0.1:3000/__blok/api/alerts | jq -e '.alerts | type == "array"'
```

## Telemetry of your other services

A service that is not BLOK sends its OpenTelemetry here too: point its exporter at the app.

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=https://shop.example.com/__blok/otlp
OTEL_EXPORTER_OTLP_HEADERS="authorization=Bearer <BLOK_OTLP_INGEST_TOKEN>"   # under `serve`; `dev` asks for none
```

`/v1/traces`, `/v1/logs` and `/v1/metrics` take OTLP/HTTP in JSON or protobuf, gzip or not, up to 4 MiB:

```bash guide-test
curl -fsS http://127.0.0.1:3000/__blok/otlp/v1/logs -H 'content-type: application/json' -d '{
  "resourceLogs": [{
    "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "warehouse" } }] },
    "scopeLogs": [{ "logRecords": [{ "severityText": "ERROR", "body": { "stringValue": "shelf 7 is empty" } }] }]
  }]
}'
for i in $(seq 20); do
  curl -fsS 'http://127.0.0.1:3000/__blok/api/logs/search?q=shelf&app=warehouse' > lines.json
  if jq -e '.lines | length > 0' lines.json; then break; fi
  sleep 1
done
jq -e '.lines[0].level == "error"' lines.json
curl -fsS 'http://127.0.0.1:3000/__blok/api/logs/count?app=warehouse&by=level&step=3600' > hourly.json
jq -e '.data.result[0] | .metric.level == "error" and .values[0][1] == "1"' hourly.json   # errors per hour
kill %1
```

- **Traces** are kept with Studio, beside the runs' own: a trace that leaves BLOK and comes back is one tree.
- **Logs** need the `logging` backend. A line's `app` is its `service.name`; its attributes are labels.
- **Metrics** need the `metrics` backend. They get Prometheus' names (`http.requests` counts as `http_requests_total`, a
  histogram in `ms` as `.._milliseconds_bucket`), with the service in `job`. Send cumulative ones, the exporters' default: a
  delta or an exponential histogram is reported back as rejected.
- With no backend for a signal, `/__blok/otlp` answers `501` and says which command adds it. A `503` (the store is not open yet)
  is retried by the exporter.

The same paths without `/__blok/otlp` work too, unless the app has a route there.

**An app that takes the telemetry of its own users** (a product that shows it to them) gives them a route of its own, and reads
it with `otlp/decode@1`, which gives one flat record per span, log line or data point, whatever the encoding, and the answer
the exporter expects:

```json
{
  "trigger": { "http": { "method": "POST", "path": "/otel/v1/traces",
    "auth": { "mode": "required", "verify": "keys/verify@1" },
    "errors": { "unsupported_media_type": 415, "invalid_request": 400, "invalid_base64": 400, "too_large": 413 } } },
  "steps": [
    { "name": "read", "node": "otlp/decode@1", "inputs": { "signal": "traces",
      "contentType": "${request.headers.content-type}", "contentBase64": "${request.rawBase64}" } },
    { "name": "keep", "node": "telemetry/keep-spans@1", "inputs": { "owner": "${auth.subject}", "spans": "${read.spans}" } }
  ],
  "result": "${read.answer}"
}
```

## What is kept

| | Metrics (`crates/blok-tsdb`) | Logs (`crates/blok-logs`) |
|---|---|---|
| Source | the process' own `/metrics`, and `up`; labels `app`, `job`, `instance` | the lines `blokctl` writes on stderr (`source: blokctl`) and what handlers print (`source: handler`, `runtime`) |
| Every | 15 s | 1 s, or 5,000 lines |
| Kept for | 90 days, 5-minute points after 15 | 7 days, up to 5 GB, the oldest day deleted first |
| Limit | 100,000 series; new ones past it are refused, said once on stderr | 10,000 lines waiting; past it a line is only on stderr, and the count of those is stored as a `warn` line |
| Lost in a crash (`kill -9`) | the last scrape or so | the lines of the last second |

No request waits for either store. A line written while answering a request that came with a
`traceparent` holds its trace id, so `trace_id=` finds it, and a handler's JSON line keeps its own
`level`, `trace_id` and `run_id`.

## Where it is

`.blok/observability/` (it ignores itself in git), or the folder `BLOK_OBSERVABILITY_DIR` names.

- **In production put it on a volume** the server can write. Without one a redeploy, or a platform
  that starts a new container, starts empty; a folder it cannot write is said on stderr and the
  app serves without the store.
- **One process owns the folder**, by a file lock. A second one (a rolling restart on the same
  volume) serves as usual, answers `503` to these queries, and takes over when the first ends.
- **Each replica keeps its own, and Studio reads them together.** A question goes to every replica of
  `serve` through the app's database, and the answer is the one a single store would give: a sum, an average or a
  quantile over all of them, and the newest lines of any. So does `blokctl studio serve`, which is in none of them.
  When a replica does not answer in 4 seconds, the answer comes without it, and says so: `"missing": [{ "replica", "why" }]`
  beside the data, and in Studio next to the period. A replica that is gone took its folder along, unless the folder is a volume.
- **The alert rules are over every replica too** (see below).

## Alerts

`alerts/rules.json` ([schema](../../schemas/v1/alert-rules.schema.json)) holds PromQL rules with
`for`, `keepFiringFor`, a `severity`, labels, annotations and `notify` targets. Under
`blokctl serve --workers` (and `blokctl dev`) one replica at a time evaluates it, the one holding
a 30-second lease; another takes over when it dies. Each firing or
resolved alert starts a durable run of `workflows/alerts/notify@1`, whose id is the
notification's, so one delivered twice runs once. An edited rule file is taken within 5 seconds,
and one with an error is refused, with the reason on stderr and the old rules kept. A rule file
that does not load at boot stops the start.

**A rule is over the metrics of every replica of `serve`**, asked through the app's database as Studio asks them, so
`sum(rate(blok_workflow_runs_total[5m])) > 100` fires on what the whole app does. A rule without an aggregation gives an alert for each replica that
trips it, with its `instance`. When a replica does not answer in 4 seconds, the rules count the others and say so: a line on stderr, the
annotation `missing` on each alert, and "Not counted" in the text of its notification. What it would have said is not known, so meanwhile alerts start
and none ends. One that was killed is given up after 90 seconds, one that stopped at once. While the app
leaves an idle database alone, the replicas are not asked: the rules then see the one that evaluates them.

Alerts and silences are in the project database, so a restart neither forgets a firing alert nor
sends it again.

A rule on `up == 0` never fires here: an app that is down evaluates nothing. Watch `/health` from
outside for that.

## The API

Under `/__blok/api`, served when Studio is (`blokctl dev`, `blokctl serve --studio`; there it takes
a token with the `blok:studio` scope). A server without the backend answers `404`
`{"errorType": "no_backend"}`, one whose store is not open yet `503`.

- `GET /metrics/query`, `GET /metrics/query_range`: PromQL, in the Prometheus HTTP API's shapes
  (the subset is in [blok-promql's README](../../crates/blok-promql/README.md); anything else is
  `422 unsupported_query`).
- `GET /logs/search?q=&level=error,warn&app=&trace_id=&run_id=&start=&end=&limit=`: newest first,
  200 lines unless told, at most 5,000. `q` takes terms, `"phrases"`, `AND`/`OR`/`NOT`.
- `GET /logs/count?by=level&step=3600`: how many lines, with the filters of the search, in the shapes of the metrics
  queries (a `matrix` with `step`, else a `vector`). `by` is a field (`level`, `app`, `environment`, `replica`, `source`, `trace_id`,
  `span_id`, `run_id`) or a label's name; `limit` is how many of its values to answer with, most lines first (20 unless told, at most
  100), and `warnings` says what was left out. A line without the value counts under an empty `metric`. `sum=durationMs` adds up that
  label's number instead. Whoever has no `seeValues` in the Studio counts only by `level`, `app`, `environment`, `replica` and `source`, without `q` and `sum`. `step` is in seconds, at most 2,000 steps; they start on whole multiples of it (UTC), and an empty one is 0.
  Lines by hour and level over 5 million lines take 30 ms on 4 cores.
- `GET /alerts` → `{ "alerts": [{ "rule", "status": "pending"|"firing"|"silenced"|"resolved", "labels",
  "annotations", "value", "activeAt", "silencedBy", .. }], "now" }`
- `GET /alerts/silences` → `{ "silences": [..] }`; `POST` with
  `{ "matchers": [{ "name": "alertname", "value": "BlokStepRetries" }], "startsAt"?, "endsAt"?, "comment"? }`
  (unix ms; now, for two hours) → `201`; `DELETE /alerts/silences/:id` ends one now. A matcher's
  `op` is `=` (default), `!=`, `=~` or `!~`.

The shapes the dashboards read are in [Dashboards in Studio](studio-dashboards.md#the-api-studio-reads).
