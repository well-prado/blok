# Observability: metrics, logs, traces and alerts

In development, Studio (`http://127.0.0.1:3000/__blok`) shows every run, step by
step. In production you need the same answers from standard tools: how many
runs fail and why (metrics), what one failed request did (logs and traces), and
a page to the on-call person when something breaks (alerts). `blokctl obs` turns
each of these on in `blok.json` and writes the configuration files for
Prometheus, Grafana and an OpenTelemetry collector. None of it sits on the
request path: a slow collector never slows a request.

## Modules

```bash
blokctl obs list
blokctl obs add metrics                      # GET /metrics (Prometheus)
blokctl obs add logging                      # NDJSON logs on stderr, with trace_id
blokctl obs add tracing --otlp-endpoint http://collector:4318   # one OTLP trace per run
blokctl obs add alerting                     # Prometheus alert rules (needs metrics)
blokctl obs add dashboards                   # Grafana dashboard + datasources (needs metrics)
blokctl obs add stack --tier lite            # docker compose: Prometheus + Grafana (full: + Loki + Tempo)
blokctl monitor --host http://127.0.0.1:3000 [--once]   # a live view in the terminal
```

| Path | Written by |
|---|---|
| `blok.json` `"observability": { "modules": [..], "otlpEndpoint": ".." }` | every `obs add` |
| `observability/alerts/blok-alerts.yml` | `alerting` |
| `observability/grafana/provisioning/...`, `observability/grafana/dashboards/blok-overview.json` | `dashboards` |
| `observability/docker-compose.yml`, `observability/prometheus.yml` | `stack` |

## Example: turn it on and read it

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl obs add metrics
blokctl obs add logging
blokctl obs add tracing --otlp-endpoint http://127.0.0.1:4318
blokctl obs add alerting
blokctl obs add dashboards
grep -A 8 '"observability"' blok.json
ls observability/alerts observability/grafana/dashboards
```

Make the starter node fail on one input, so there is an error to look at:

```js file=nodes/v1/greet/greet.mjs
export default async function execute(input) {
  if (input.name === "boom") throw new Error("kaboom");
  return { greeting: `Hello, ${input.name}!` };
}
```

Run the production server, send one good and one failing request, and read the
metrics. Under `blokctl serve`, `/metrics` answers only the bearer token in
`BLOK_METRICS_TOKEN` (what your Prometheus scraper sends) or an operator token
with the `blok:studio` scope, since it maps every route of the app:

```bash guide-test
BLOK_METRICS_TOKEN=scrape-secret blokctl serve --port 3000 > serve.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

curl -s -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ana"}'
curl -s -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' \
  -H 'traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01' \
  -d '{"name": "boom"}'

curl -s http://127.0.0.1:3000/metrics -H 'authorization: Bearer scrape-secret' \
  | grep 'blok_workflow_runs_total{service="shop",workflow="workflows/hello@1",status="ok"} 1'
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/metrics)" = 401
```

The failed run wrote one JSON line to stderr, carrying the caller's trace id, so
you can find the logs of one request in Loki or CloudWatch:

```bash guide-test
grep '"level":"error"' serve.log | grep '"trace_id":"4bf92f3577b34da6a3ce929d0e0e4736"'
kill %1
wait %1 || true
```

In development every endpoint is open, and `blokctl monitor` gives a live view
of health, recent runs and metrics in the terminal (against `serve`, start it
with `--studio` and pass a `blok:studio` token with `--token`):

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
curl -s -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ana"}'
blokctl monitor --host http://127.0.0.1:3000 --once | grep 'Prometheus /metrics: ACTIVE'
kill %1
```

## Log and measure from a node

`ctx.log` writes one line of the log and `ctx.metrics` feeds a metric of your own. The host adds the run, the step, the workflow, the
attempt and the trace to every line, so a node only says what it knows:

```js file=nodes/v1/greet/greet.mjs
export default async function execute(input, ctx) {
  const started = performance.now();
  ctx.log.info("greeting", { customer: input.name, token: "never shown" });
  ctx.metrics.count("greetings", 1, { language: "en" });
  ctx.metrics.time("greeting_ms", performance.now() - started);
  console.log("a print is a line too");
  return { greeting: `Hello, ${input.name}!` };
}
```

```bash guide-test
BLOK_METRICS_TOKEN=scrape-secret blokctl serve --port 3000 > serve.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
curl -s -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ana"}'
grep '"msg":"greeting"' serve.log | grep '"customer":"Ana"' | grep '"run_id":"' | grep '"token":"\[REDACTED\]"'
grep '"msg":"a print is a line too"' serve.log | grep '"workflow":"workflows/hello@1"'
curl -s http://127.0.0.1:3000/metrics -H 'authorization: Bearer scrape-secret' | grep 'greetings{service="shop",language="en"} 1'
kill %1
wait %1 || true
```

| Language | Log | Metric |
|---|---|---|
| Node.js, Bun | `ctx.log.info("paid", { cents: 990 })` | `ctx.metrics.count("orders_paid", 1, { plan: "pro" })` |
| Python | `ctx["log"].info("paid", cents=990)` | `ctx["metrics"].count("orders_paid", 1, {"plan": "pro"})` |
| Ruby | `ctx["log"].info("paid", cents: 990)` | `ctx["metrics"].count("orders_paid", 1, plan: "pro")` |
| PHP | `$ctx['log']->info('paid', ['cents' => 990])` | `$ctx['metrics']->count('orders_paid', 1, ['plan' => 'pro'])` |
| Elixir | `Blok.Log.info(ctx, "paid", %{cents: 990})` | `Blok.Metrics.count(ctx, "orders_paid", 1, %{plan: "pro"})` |
| Go | `blok.Log(ctx).Info("paid", blok.Fields{"cents": 990})` | `blok.Metrics(ctx).Count("orders_paid", 1, blok.Fields{"plan": "pro"})` |
| Rust | `log().info("paid", json!({ "cents": 990 }))` | `metrics().count("orders_paid", 1, json!({ "plan": "pro" }))` |
| Java, Kotlin | `Blok.log(ctx).info("paid", Map.of("cents", 990))` | `Blok.metrics(ctx).count("orders_paid", 1, Map.of("plan", "pro"))` |
| C# | `Blok.Log.Info("paid", new { cents = 990 })` | `Blok.Metrics.Count("orders_paid", 1, new { plan = "pro" })` |
| Swift | `Log(ctx).info("paid", ["cents": 990])` | `Metrics(ctx).count("orders_paid", 1, ["plan": "pro"])` |
| Dart | `Log(ctx).info('paid', {'cents': 990})` | `Metrics(ctx).count('orders_paid', 1, {'plan': 'pro'})` |

- **Levels** are `debug`, `info`, `warn` and `error`. Names in `redact` hide their field here too. A field named like one of the host's
  (`run_id`, `level`, `time`, ...) is written as `field.run_id`.
- **What you print** in JavaScript, Python, Ruby, PHP and Dart while a request runs is a line with its run as well (`"source": "handler"`). In the
  other languages, and in a child process, a print stays plain text: use the log. Under `blokctl dev` prints stay as you wrote them.
- **Metrics**: `count` adds, `gauge` sets the value of now, `time` puts milliseconds in a histogram. They need the `metrics` module, and each
  replica counts its own from zero, as Prometheus expects (`sum(rate(orders_paid[5m]))`).
- **A name** has lowercase letters, digits and `_`, and one kind. A wrong name or label is left out, with one warning in the log.
- **Labels are for few values** (a plan, a country, an error code). Past 2,000 label sets the new ones are summed under `__other__`; never use a user or an
  order id: put it in the log.
- **A retry counts again**: a metric says how often the handler did something. A step that finished is not run again when its run resumes, so
  it does not count twice. Count business facts, such as orders paid, with a query in `observability.metrics`.

## What each signal tells you

- **Metrics** (`/metrics`): runs by workflow and outcome
  (`blok_workflow_runs_total`), run and step latency histograms, retries, open
  durable runs, journal lag, `ctx.sql` and pool use. The `alerting` rules page on
  error rate, p99 latency, retry storms, stuck runs and lost telemetry; the
  Grafana dashboard plots the same.
- **Logs** (`logging`): one NDJSON line per event on stderr, with `level`,
  `service`, `msg` and the request's `trace_id`. Ship stderr with your platform's
  log agent. A workflow route that answers 4xx or 5xx also writes
  `refused POST /orders/:id status=403 error=forbidden caller=usr_1 workflow=orders/pay@1`:
  the route as declared, never the real path, the message, the headers or the body.
- **Traces** (`tracing`): each run is one trace and each step a span, exported
  over OTLP/HTTP to `otlpEndpoint` (or `OTEL_EXPORTER_OTLP_ENDPOINT`). An incoming
  W3C `traceparent` joins the caller's trace, and `http/request@1` passes it on,
  so a call across services is one trace ([ADR 0038](../architecture/adr-0038-services-and-distributed-traces.md)).
- **Studio** (`/__blok`, in `dev`; `serve --studio` to opt in): the runs with their
  steps and, where [`keepValues`](studio-api.md#what-the-app-keeps) says so, their inputs and outputs. Failed, slow (1 s or more) and durable runs, and those in a caller's trace, are always
  there. Of the plain ones each process keeps up to 200 a second, and up to 10 a second of one workflow, so a
  route polled all day does not fill the disk: `BLOK_TRACE_RUNS_PER_SECOND` changes the first number (a workflow
  gets a twentieth of it, or 10 when that is more), `all` keeps every run ([ADR 0059](../architecture/adr-0059-fast-runs-chosen-by-the-engine.md)). To count
  requests use `/metrics`, which sees them all.
- **Percentiles in SQL**: the project database counts every run by how long it took, whatever Studio keeps, for 8 days.
  `blok_run_durations` has a row per workflow and ten minutes, and a column per bucket of `blok_workflow_duration_ms`:
  `ms_1` counts the runs of up to 1 ms, `ms_2_5` those above 1 and up to 2.5 ms, and so on to `ms_30000` and `ms_over`.
  `ms_350`, `ms_750`, `ms_1500`, `ms_2000` and `ms_3500` split four of them: `ms_1500` has the runs of 1 to 1.5 s, which `ms_2500` counts
  too, and is null in a row an older BLOK began. Do not take a
  percentile from `blok_trace_runs`: past the budget its rows are mostly the slow and failed runs. Each execution
  counts, so a durable run that waited and went on counts more than once. A run reaches the table about 5 s after it ends.
  The bucket each workflow's p95 falls in, over the last hour (Postgres):

  ```sql
  WITH runs AS (
    SELECT workflow_id, up_to_ms, SUM(n) AS n
    FROM blok_run_durations, LATERAL (VALUES
      (1, ms_1), (2.5, ms_2_5), (5, ms_5), (10, ms_10), (25, ms_25), (50, ms_50), (100, ms_100), (250, ms_250),
      (500, ms_500), (1000, ms_1000), (2500, ms_2500), (5000, ms_5000), (10000, ms_10000), (30000, ms_30000),
      ('Infinity'::float8, ms_over)) AS bucket(up_to_ms, n)
    WHERE window_start_ms >= (extract(epoch FROM now()) * 1000)::bigint - 3600000
    GROUP BY workflow_id, up_to_ms
  ), ranked AS (
    SELECT workflow_id, up_to_ms, SUM(n) OVER (PARTITION BY workflow_id ORDER BY up_to_ms) AS so_far,
           SUM(n) OVER (PARTITION BY workflow_id) AS total
    FROM runs
  )
  SELECT workflow_id, MIN(up_to_ms) AS p95_up_to_ms FROM ranked WHERE so_far >= 0.95 * total AND total > 0 GROUP BY workflow_id;
  ```

An app can also keep its own metrics, logs and alerts, with no Prometheus or Loki beside it:
`--backend blok`, in [its own guide](own-observability.md).

To try the whole stack on your machine (Docker needed):

```bash
blokctl obs add stack --tier full
docker compose -f observability/docker-compose.yml up -d   # Grafana on :3001, Prometheus on :9090
```

## Pitfalls

- **Set `BLOK_METRICS_TOKEN` for your scraper.** Without it, `/metrics` under
  `serve` answers only `blok:studio` tokens; never open it to the internet.
- **Secrets are redacted by key name** (`password`, `token`, `apiKey`, `cardNumber`, ...)
  in logs and Studio; add your own with `blok.json` `"redact": ["iban", "taxId"]`.
  A run keeps the real values in the database until it ends, so a retry can read
  them; then its input, output and steps lose them. Set `BLOK_JOURNAL_KEY`
  (`openssl rand -base64 32`) to seal them meanwhile. Name a request header no run may store, such as a card typed on your
  page, in `"neverStore": ["x-card-secret"]`; a retry then reads `"[REDACTED]"`.
- **Do not log data you need later.** Return it or store it: a log may be sampled,
  cut (64 KiB a message) or deleted.
- **`stack` is for local use.** In production, point Prometheus and your OTLP
  collector at the app instead of running the compose file next to it.

## Reference

- [ADR 0031: observability off the request path](../architecture/adr-0031-observability-off-the-request-path.md),
  [ADR 0038: services and distributed traces](../architecture/adr-0038-services-and-distributed-traces.md),
  [ADR 0030 and addendum: redaction](../architecture/adr-0030-jwt-for-a-payment-gateway.md),
  [observability architecture](../history/architecture/observability.md)
- [CLI reference](../reference/cli.md), [blok.json reference](../reference/blok-json.md),
  [versioning](../releases/versioning.md)
