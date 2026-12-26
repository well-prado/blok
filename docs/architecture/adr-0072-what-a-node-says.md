# ADR 0072: What a node says

Status: accepted (2026-12-26). Issues: BLOK-407, BLOK-408. Builds on ADR 0019 and 0025 (local workers), ADR 0031 (observability off the
request path) and ADR 0030 (redaction).

## Context

A handler's `console.log` reached the log as bare text: with eight requests in one worker, nobody could say which run wrote which line. And an
app could count nothing of its own inside a node: its only metrics were SQL gauges read at each scrape (`observability.metrics`).

## Decision

- **Every handler language has `ctx.log` and `ctx.metrics`.** `log`: `debug`, `info`, `warn`, `error`, each with a message and fields.
  `metrics`: `count`, `gauge`, `time` (milliseconds), each with a name, a value and labels.
- **The node says it, the host signs it.** The worker sends a frame with the id of its request (`"call": "log"` or `"metric"`), and the host adds the
  run, the step, the workflow, the node, the attempt and the trace. So a line cannot carry another request's run, and one of a request that was
  given up still carries its own.
- **No answer, no wait.** Unlike `ctx.sql`, these frames get no reply. They leave on the same pipe as the output and arrive before it, so the
  lines of a run are written before its answer.
- **Saying never fails the node.** A field no JSON holds is sent as text, a wrong metric is left out with one warning for its name.
- **What is printed is a line too, where the language lets us see who printed.** JavaScript (`AsyncLocalStorage`), Python (`contextvars`), and Ruby,
  PHP and Dart, whose workers run one request at a time. A print of the other languages, of a child process or of code that runs between requests
  stays text on stderr, as before.
- **Fields are flat, and the host's names win.** A field called like a key the host or the log store reads (`run_id`, `level`, `time`, ...) is
  written as `field.<name>`. A print that is itself a JSON object (pino, structlog) keeps its own time, level and text, and gains the run.
- **Redaction as everywhere**: by the key names of `redact`, before the line leaves the engine.
- **Metrics are summed in the process**, beside the host's own, so `/metrics`, `--backend blok` and the alerts read them with nothing new.

## Limits of a metric

A name has lowercase letters, digits and `_`, does not start with a digit or `blok_`, and has one kind. At most 200 names, 10 labels in a measure
and 200 bytes in a label's value. Past 2,000 label sets a name's new ones are summed under `__other__`, so a user id used as a label costs a
bounded amount of memory and says so in the graph.

## What a retry does

A metric counts what the handler did: a step tried three times counts three times, and a finished step that a resumed run reads from the journal
does not run and does not count. To count business facts once (orders paid), take them from the database with `observability.metrics`, or measure
after the effect, where a retry has nothing left to do. Counters start at zero with each process, and each replica has its own, as Prometheus expects.

Handlers behind a remote gRPC sidecar and WASI packages have neither yet: a line of theirs is what they print.

## Alternatives

- **Parsing what the handler prints.** It works in no language with threads, and a line with the run inside is a line the handler can forge.
- **An OpenTelemetry SDK in each language.** Thirteen dependencies, each exporting by itself, each with its own idea of the trace.
- **Metrics through the database.** Exact over replicas and restarts, and a write per measure on the request path.

## Cost

A Node.js node in a POST route, 50 connections, one local machine with 4 CPUs, 26,000 requests a second: a node that says nothing costs what it
did before; one `ctx.metrics.count` a request takes about 4% off the throughput, one `ctx.log.info` or one `console.log` about 8%, the line written to
a file included. `step_cost` (`BLOK_BENCH=1`) measures a step of a worker with a line and with a metric.
