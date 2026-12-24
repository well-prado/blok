# BLOK against NestJS, Laravel, Temporal and Inngest (BLOK-51)

The same small API in BLOK, NestJS and Laravel, and the same durable workflow in BLOK, Temporal and
Inngest: throughput, latency, memory and the code each one takes.

In short: on a plain API BLOK answers 1.45 times as many reads and 1.27 times as many writes as NestJS, in
a quarter of its memory, and it runs the durable workflow at more than ten times the rate of Temporal and Inngest.

## Results, 2026-12-23

One GitHub-hosted runner (4 vCPUs of an AMD EPYC 9V45, 16 GB), one contender after the other in the same job
([run](https://github.com/well-prado/blok/actions/runs/51437433411)). BLOK after 3.0.0-beta.24 (BLOK-256 and
BLOK-257, commit `789d845`), NestJS 12 on Fastify, Laravel 13 on Octane with FrankenPHP, Temporal 1.29.7,
Inngest 1.59.0, Node.js 24, Postgres 17.

### The API

`GET /orders/:id` reads a row by primary key; `POST /orders` checks the body and inserts one.

| | BLOK | NestJS | Laravel |
|---|---|---|---|
| GET, 50 connections, requests/s | **24,836** | 17,104 | 2,040 |
| GET, 50 connections, p50 / p99 (ms) | **1.9 / 4.3** | 2.8 / 5.3 | 23.8 / 35.1 |
| GET, 1 connection, requests/s | **6,991** | 6,444 | 1,096 |
| GET, 1 connection, p50 / p99 (ms) | **0.13** / 1.53 | 0.15 / **0.85** | 0.84 / 4.80 |
| POST, 50 connections, requests/s | **16,786** | 13,263 | 1,633 |
| POST, 50 connections, p50 / p99 (ms) | **2.7 / 52.7** | 3.5 / 65.0 | 29.3 / 48.6 |
| POST, 1 connection, requests/s | **3,826** | 3,392 | 898 |
| POST, 1 connection, p50 / p99 (ms) | **0.24 / 2.23** | 0.26 / 2.56 | 1.04 / 5.30 |
| Memory at rest (MiB) | **21** | 57 | 95 |
| Memory after the load (MiB) | **45** | 189 | 159 |
| Lines of code | **33** | 60 | 37 |

**What changed.** Two days earlier, on beta.11 and another processor, BLOK read at 0.75 of NestJS's rate and wrote at 0.12 of it: any
route with a write was a durable run, recorded before and after the step. The engine now sees that a route has
one commit and needs no record to resume ([ADR 0059](../architecture/adr-0059-fast-runs-chosen-by-the-engine.md)).
The workflow files are the same.

### The durable workflow

`POST /checkout` reserves an order, charges it at a payment provider that takes 20 ms, and settles
it; a declined card releases the order. All three finish every order once and undo the declined one.

| | BLOK | Temporal | Inngest |
|---|---|---|---|
| Burst of 2,000: settled a second | **558** | 31 | 48 |
| Burst: request to settled, p50 / p99 (ms) | **73 / 155** | 33,146 / 55,438 | 21,469 / 39,861 |
| 20 a second: request to settled, p50 / p99 (ms) | **24 / 35** | 298 / 542 | 230 / 428 |
| Memory at rest (MiB) | **42** | 236 | 87 |
| Memory after the load (MiB) | **44** | 830 | 346 |
| Containers besides Postgres | **1** | 2 | 3 |
| Lines of code | **31** | 71 | 59 |

## What this does not say

- **BLOK uses both CPUs; NestJS runs as one Node.js process, which uses little more than one.** That is its default. With
  a process per CPU it would answer more, at the cost of that much more memory. On a slower
  4-vCPU cloud machine, with a BLOK built without link-time optimization, NestJS was ahead: 15,000 reads a second against 11,300 on
  half the CPU, and 9,300 writes against 8,500.
- **BLOK kept the history of 200 plain runs a second, its default**, not of every request
  (`BLOK_TRACE_RUNS_PER_SECOND`). Keeping all of them took about a quarter off its reads and a third off its writes on
  that slower machine. NestJS and Laravel keep none.
- **Only a route with one commit is this fast.** A write behind an `Idempotency-Key`, or with more than one
  effect, is a durable run and costs what one costs, as the workflow below.
- **Every engine runs with its defaults**, on two CPUs shared with its application, with one Postgres
  on a third. Temporal is its `auto-setup` image, meant for development; a tuned Temporal cluster on
  more machines goes far beyond these numbers. This compares one small machine, not their limits.
- **BLOK answers when the order is settled; the other two answer first and work after.** So in the
  burst Inngest accepts 1,194 requests a second (Temporal 243, BLOK 558) and queues them. BLOK's
  50 open requests also keep its backlog short, which its burst latency benefits from. The steady
  row, where nobody has a backlog, is the fair one for latency.
- **The BLOK app uses built-in nodes only**, which run inside the host. A handler in Node.js or
  Python adds its worker processes, about 100 MiB per language, and a call to them.
- Lines are the non-empty lines of routes, workflows, queries and handlers, without configuration
  and migrations. A line of JSON and a line of TypeScript are not the same thing. In characters
  without spaces: API 1,235 (BLOK), 1,979 (NestJS), 928 (Laravel); workflow 1,584 (BLOK), 2,740
  (Temporal), 2,129 (Inngest).
- Hosted runners differ between runs. Compare columns of one run, not runs.

## How it runs

```sh
bench/compare/run.sh blok     # or nest, laravel, temporal, inngest
```

It needs Docker, Node.js 24, `jq`, `wrk` and four CPUs. `compose.yml` pins each part to its CPUs:
the contender with its own engine on two, Postgres on one, the payment provider and the load
generator on the last. The script first checks that a contender gives the same answers as the
others, then loads it with `wrk` for 15 seconds a row, and sends the checkouts with `durable.mjs`,
which reads the times from the orders table. `.github/workflows/compare.yml` runs all five, with `source: true` on the
branch's own code.
