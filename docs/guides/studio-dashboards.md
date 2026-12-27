# Dashboards in Studio

Studio draws an app's dashboards without Grafana (CLOUD-12): panels on its metrics, its logs and
its runs, from JSON files kept in the app. `blokctl obs add dashboards --backend blok` writes the
BLOK overview, and a Grafana dashboard converts with `blokctl obs import-grafana` (CLOUD-13).

Studio's Panels page (`/__blok/studio/panels`) opens on an overview of the app that needs no file,
and lists the app's own dashboards beside it. Logs and alerts are its other two tabs.

**New dashboard** and **Edit** make a dashboard on the page: lines, bars, numbers, runs and logs of what the app keeps, without
a query to write, saved as the same file. The tab of alerts makes and changes the rules of `alerts/rules.json` the same way.
Both need the right to edit: `blokctl dev`, not `serve`.

```bash guide-test
blokctl init shop && cd shop
blokctl obs add metrics                       # the counters the panels draw
blokctl obs add dashboards --backend blok     # dashboards/blok-overview.json
```

`runs` and `text` panels work with that alone. The metric and log panels read what the app keeps
itself (ADR 0047): turn it on with `blokctl obs add metrics --backend blok` and
`blokctl obs add logging --backend blok`. Without them Studio says so on those panels.

A Grafana export converts the same way, with what it could not convert listed as warnings:

```json file=orders-grafana.json
{
  "title": "Orders",
  "panels": [
    { "id": 1, "title": "Runs / s", "type": "timeseries", "gridPos": { "x": 0, "y": 0, "w": 12, "h": 8 },
      "targets": [{ "expr": "sum(rate(blok_workflow_runs_total[5m]))", "legendFormat": "runs" }] }
  ]
}
```

```bash guide-test
blokctl obs import-grafana orders-grafana.json   # dashboards/orders.json
```

`blokctl obs add dashboards` without `--backend` (or `--backend grafana`) keeps writing the
Grafana dashboard and datasources under `observability/grafana/`, as before; the choice is kept in
`blok.json` (`observability.dashboardsBackend`). With `--backend blok` and the `stack` module, the
Grafana files are written too, since the stack's Grafana needs them.

What the app keeps, for how long and where: [Metrics, logs and alerts kept by the app](own-observability.md).

## The dashboard file

`dashboards/<name>.json`, where `<name>` is letters, digits, `-` and `_`. Its schema is
[`schemas/v1/dashboard.schema.json`](../../schemas/v1/dashboard.schema.json) (field reference:
[dashboard.md](../reference/dashboard.md)); `blokctl check` (and `init`, `new`) writes a copy to
`.blok/dashboard.schema.json`, which a dashboard names for editors:

```json file=dashboards/payments.json
{
  "$schema": "../.blok/dashboard.schema.json",
  "title": "Payments",
  "refresh": "30s",
  "time": { "from": "now-1h", "to": "now" },
  "variables": [
    { "name": "workflow", "type": "query", "query": "label_values(blok_workflow_runs_total, workflow)", "includeAll": true }
  ],
  "panels": [
    {
      "id": 1, "title": "Runs / s", "type": "timeseries", "unit": "reqps",
      "queries": [{ "expr": "sum by (status) (rate(blok_workflow_runs_total{workflow=~\"$workflow\"}[5m]))", "legend": "{{status}}" }],
      "grid": { "x": 0, "y": 0, "w": 12, "h": 8 }
    },
    {
      "id": 2, "title": "Error rate", "type": "stat", "unit": "percentunit", "decimals": 1,
      "thresholds": [{ "value": null, "color": "green" }, { "value": 0.05, "color": "red" }],
      "queries": [{ "expr": "sum(rate(blok_workflow_runs_total{status=\"error\"}[5m])) / sum(rate(blok_workflow_runs_total[5m]))" }],
      "grid": { "x": 12, "y": 0, "w": 4, "h": 4 }
    },
    { "id": 3, "title": "Errors", "type": "logs", "queries": [{ "expr": "timeout" }], "options": { "level": "error" }, "grid": { "x": 0, "y": 8, "w": 12, "h": 8 } },
    { "id": 4, "title": "Latest runs", "type": "runs", "options": { "status": "failed", "limit": 20 }, "grid": { "x": 12, "y": 8, "w": 12, "h": 8 } }
  ]
}
```

The API lists them:

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &     # dev.log has the address of the Studio
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:3000/health
curl -fsS http://127.0.0.1:3000/__blok/api/dashboards | jq -e '[.dashboards[].name] == ["blok-overview", "orders", "payments"]'
curl -fsS http://127.0.0.1:3000/__blok/api/dashboards/payments | jq -e '.panels | length == 4'
kill %1
```

| Panel `type` | Draws | Queries |
|---|---|---|
| `timeseries` | lines over the range (`query_range`) | PromQL, one or more |
| `stat` | each series' value at the end of the range (`query`) | PromQL |
| `gauge` | a semicircle per series, `min`/`max` (else 0–1 for `percentunit`, 0–100 for `percent`) | PromQL |
| `bar` | a horizontal bar per series | PromQL |
| `table` | a row per series: its labels and value | PromQL |
| `timeseries`, `stat`, `gauge`, `bar`, `table` with `options.source: "logs"` | the count of log lines, or the sum of a number in them | each query's `expr` is a search text; `options.by`, `options.sum`, `options.every`, `options.level`, `options.app`, `options.limit` |
| `logs` | log lines of the range | the first query's `expr` is the search text; `options.level`, `options.app`, `options.limit` |
| `runs` | the latest runs (Studio's runs API) | none; `options.workflow`, `options.status`, `options.limit` |
| `text` | `content` | none |

A panel of errors per hour and app, from the logs alone (a query with an empty `expr` counts every line):

```json
{
  "id": 5, "title": "Errors per hour", "type": "timeseries",
  "queries": [{ "expr": "" }],
  "options": { "source": "logs", "level": "error", "by": "app", "every": "1h" },
  "grid": { "x": 0, "y": 16, "w": 12, "h": 8 }
}
```

- **Grid:** 24 columns, rows of 30 px, as Grafana's `gridPos`. Positions are clamped into the grid
  and a panel that overlaps one above it is pushed down.
- **Units** are Grafana's ids (`short`, `none`, `percent`, `percentunit`, `ns`, `µs`, `ms`, `s`,
  `bytes`, `decbytes`, `reqps`, `ops`, `Bps`, `bps`); any other is shown as a suffix. `decimals`
  fixes the decimals; `noValue` is shown when a query returns no series.
- **Thresholds:** a value takes the color of the highest step at or below it (`null` is the base);
  colors are CSS colors or Grafana names (`green`, `dark-red`, `semi-dark-yellow`).
- **Variables** (`query`, `custom`, `interval`, `constant`) show above the panels; a query reads
  one as `$name`, `${name}` or `[[name]]`; several values become `(a|b)`, All becomes `.*`. A
  `query` variable's options come from an instant query; `label_values(metric, label)` runs as
  `sum by (label) (metric)`. `$__interval`, `$__rate_interval` (4 × the step, at least 1m) and
  `$__range` are filled from the range.
- **Time and refresh:** the range picker (15 minutes to 30 days) starts from `time`; the panels are
  read again every `refresh` (15 s without one, never with `off`).

## The API Studio reads

All under `/__blok/api`, behind Studio's auth (a token with the `blok:studio` scope under
`serve --studio`).

Under `blokctl dev` there is no sign-in, so `/__blok` answers only this machine: a `Host` that is
`localhost`, `*.localhost` or an IP address, and pages served from here. Another site's page gets
`403`. To open it under another name (a tunnel, a name in `/etc/hosts`), start dev with
`BLOK_DEV_ALLOWED_HOSTS=shop.tunnel.example` (names split by commas, no ports).

### Dashboards (blok-server, read-only)

- `GET /__blok/api/dashboards` → `{ "dashboards": [{ "name", "title", "panels", "file", "error"? }] }`,
  one entry per `dashboards/<name>.json`, by name; a file that is not a JSON object is listed with
  `error`. No folder: `{ "dashboards": [] }`.
- `GET /__blok/api/dashboards/:name` (`:name` with or without `.json`) → the file's JSON as is.
  400 `invalid_name` for a name that is not letters, digits, `-`, `_`; 404 `not_found`; 422
  `invalid_dashboard` for a file that is not a JSON object.

### Metrics (the metrics backend, CLOUD-10/11)

The [Prometheus HTTP API](https://prometheus.io/docs/prometheus/latest/querying/api/) subset of
ADR 0047:

- `GET /__blok/api/metrics/query?query=<PromQL>&time=<unix seconds>`
- `GET /__blok/api/metrics/query_range?query=<PromQL>&start=<unix s>&end=<unix s>&step=<seconds>`

Answer `200 { "status": "success", "data": { "resultType": "matrix" | "vector" | "scalar", "result": [...] }, "warnings"?: [..] }`,
with samples as `[<unix seconds>, "<value as a string>"]` (a matrix item `{ "metric": {..}, "values": [[t, "v"], ..] }`,
a vector item `{ "metric": {..}, "value": [t, "v"] }`, a scalar `[t, "v"]`). A query outside the
supported subset answers `422 { "status": "error", "errorType": "unsupported_query", "error": "<why>" }`,
which the panel shows as its error; any other `{ "status": "error", "error" }` is shown too.
`404` or `503` means no metrics backend runs: Studio shows "enable with
`blokctl obs add metrics --backend blok`". Studio probes the backend with the query `1`
(any answer but 404/503 means it runs).

### Logs (the logs backend, CLOUD-14)

- `GET /__blok/api/logs/search?q=&level=&app=&trace_id=&run_id=&start=&end=&limit=` (`start`/`end`
  in unix seconds) → `{ "lines": [{ "time", "level", "app", "message", "trace_id"?, "run_id"?, "labels" }] }`,
  `time` an RFC 3339 string or unix milliseconds. `404`/`503`: no logs backend.
- `GET /__blok/api/logs/count?by=&sum=&step=` with the same filters → the metrics answers' shapes: a `matrix` with
  `step` (seconds), else a `vector`. See [the API](own-observability.md#the-api).

### Runs

`runs` panels use the runs API Studio already reads (`GET /__blok/runs?workflow=&status=&limit=`).

## Importing a Grafana dashboard

`blokctl obs import-grafana <file.json> [--out dashboards/<name>.json] [--force]` and Studio run
the same mapping (Rust in `crates/blok-cli/src/commands/obs/grafana_import.rs`, TypeScript in
`apps/studio/src/lib/grafanaImport.ts`, both checked against
`crates/blok-cli/tests/fixtures/grafana-import/`). The file is an export (Share → Export) or the
API's `{ "dashboard": {...} }`; the default name is the title in kebab case.

| Grafana | BLOK |
|---|---|
| `timeseries`, `graph` | `timeseries` |
| `stat`, `singlestat` | `stat` |
| `gauge` | `gauge` |
| `table`, `table-old` | `table` |
| `bargauge`, `barchart` | `bar` |
| `logs` (LogQL `{app="x", level="y"} \|= "text"`) | `logs` (`options.app`/`level`, the `\|=` text as the search; anything else dropped with a warning) |
| `text` | `text` (`options.content`) |
| any other type | `text` placeholder that keeps the queries, with a warning |
| `targets[].expr`, `legendFormat` (`__auto` dropped) | `queries[].expr`, `legend`; hidden targets skipped, targets without `expr` dropped with a warning |
| `gridPos` (24 columns); schema < 16 `rows[].panels[].span` | `grid` |
| rows | flattened: a collapsed row's panels take its place and push the rest down |
| `fieldConfig.defaults.unit` (`yaxes[0].format`, `format`), `decimals`, `min`, `max`, `noValue`, `thresholds.steps`; singlestat `thresholds` + `colors` | `unit`, `decimals`, `min`, `max`, `noValue`, `thresholds` |
| `templating.list` of type `query`, `custom`, `interval`, `constant` | `variables`; `datasource` ones dropped, others dropped with a warning |
| `$__rate_interval`, `$__interval` | a fixed `5m`, with a warning |
| a trailing `or vector(N)` | removed, `noValue: "N"` (keeps the query inside the PromQL subset) |
| datasource references, `uid`, `schemaVersion`, links, annotations | dropped |

The BLOK overview `obs add dashboards --backend blok` writes is the Grafana overview through this
importer, so the two keep the same 16 panels; a test fails if the import ever warns on it.

## What the metrics backend must answer for the overview

The overview's queries use selectors with matchers, `rate`, `sum`/`max` with `by`,
`histogram_quantile`, and arithmetic between two aggregated vectors with no labels
(`sum(rate(a[5m])) / sum(rate(b[5m]))` in "Error rate", `rate(a) + rate(b)` inside `sum` in
"Telemetry pipeline"). A backend that refuses vector-to-vector arithmetic shows those two panels'
`unsupported_query` error; the other 14 need only the subset ADR 0047 lists.
