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
kill %1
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
- **Each replica keeps its own.** With several replicas Studio shows the series and lines of the
  replica that answered. To see all of them together keep Prometheus or a log collector.

## Alerts

`alerts/rules.json` ([schema](../../schemas/v1/alert-rules.schema.json)) holds PromQL rules with
`for`, `keepFiringFor`, a `severity`, labels, annotations and `notify` targets. Under
`blokctl serve --workers` (and `blokctl dev`) one replica at a time evaluates it, the one holding
a 30-second lease, over **its own metrics**; another takes over when it dies. Each firing or
resolved alert starts a durable run of `workflows/alerts/notify@1`, whose id is the
notification's, so one delivered twice runs once. An edited rule file is taken within 5 seconds,
and one with an error is refused, with the reason on stderr and the old rules kept. A rule file
that does not load at boot stops the start.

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
- `GET /alerts` → `{ "alerts": [{ "rule", "status": "pending"|"firing"|"silenced"|"resolved", "labels",
  "annotations", "value", "activeAt", "silencedBy", .. }], "now" }`
- `GET /alerts/silences` → `{ "silences": [..] }`; `POST` with
  `{ "matchers": [{ "name": "alertname", "value": "BlokStepRetries" }], "startsAt"?, "endsAt"?, "comment"? }`
  (unix ms; now, for two hours) → `201`; `DELETE /alerts/silences/:id` ends one now. A matcher's
  `op` is `=` (default), `!=`, `=~` or `!~`.

The shapes the dashboards read are in [Dashboards in Studio](studio-dashboards.md#the-api-studio-reads).
