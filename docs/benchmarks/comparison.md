# BLOK against NestJS, Laravel, Temporal and Inngest (BLOK-51)

The same small API in BLOK, NestJS and Laravel, and the same durable workflow in BLOK, Temporal and
Inngest: throughput, latency, memory and the code each one takes.

In short: BLOK answers more writes than NestJS (1.14 to 1.27 times) in a quarter of its memory, and it runs the durable workflow at ten
or more times the rate of Temporal and Inngest. **On reads the winner depends on the machine:** BLOK gave 1.45 times NestJS's rate on
an AMD EPYC runner and 0.91 of it on an older Intel Xeon.

## Results on 3.0.0-beta.43, 2026-12-27

A cloud container with 4 vCPUs of an Intel Xeon at 2.30 GHz and 15 GB, one contender at a time, 8 seconds a row. The versions of the others are those
of the table below. BLOK and NestJS ran five times, taking turns, and the table has the median (in brackets, the lowest and highest); the others ran twice.

| | BLOK | NestJS | Laravel |
|---|---|---|---|
| GET, 50 connections, requests/s | 17,347 (16,742 to 18,238) | **19,090** (16,072 to 19,846) | 1,604 to 1,711 |
| GET, 50 connections, p50 / p99 (ms) | 2.8 / **5.5** | **2.5** / 5.9 | about 30 / 39 to 45 |
| GET, 1 connection, requests/s | 4,866 (4,570 to 4,936) | 4,939 (4,833 to 5,348) | 690 to 776 |
| POST, 50 connections, requests/s | **13,823** (13,162 to 14,066) | 12,161 (9,802 to 12,588) | 1,394 to 1,401 |
| POST, 50 connections, p50 / p99 (ms) | **3.4** / 8.9 | 3.8 / 9.1 (once 79) | about 35 / 47 to 50 |
| POST, 1 connection, requests/s | **3,030** (2,808 to 3,264) | 2,519 (2,171 to 3,159) | 580 to 619 |
| Memory at rest / after the load (MiB) | **25 / 41** | 57 to 61 / 188 | 93 to 126 / 152 to 184 |

| The durable workflow, two runs | BLOK | Temporal | Inngest |
|---|---|---|---|
| Burst of 2,000: settled a second | **557** | 27 to 28 | 54 to 55 |
| Burst: request to settled, p50 / p99 (ms) | **75 / 99 to 107** | 33,434 to 33,804 / 61,663 to 63,731 | 18,109 to 19,597 / 34,699 to 35,541 |
| 20 a second: request to settled, p50 / p99 (ms) | **26 / 39 to 40** | 300 to 305 / 483 to 539 | 237 to 245 / 402 to 408 |
| Memory after the load (MiB) | **47 to 52** | 823 to 834 | 351 to 354 |

- **On this processor NestJS reads about 10% faster at 50 connections**, on one Node.js process where BLOK has both CPUs. With one connection they are equal.
- What [this does not say](#what-this-does-not-say) holds here too, above all that every engine runs with its defaults on two CPUs.
- beta.42 gave the same as beta.43 ([release against release](beta-43.md)).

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
