# BLOK against NestJS, Laravel, Temporal and Inngest (BLOK-51)

The same small API in BLOK, NestJS and Laravel, and the same durable workflow in BLOK, Temporal and
Inngest: throughput, latency, memory and the code each one takes.

In short: BLOK runs the durable workflow at several times the rate of Temporal and Inngest in a
seventh of their memory or less. On a plain API it reads at three quarters of NestJS's rate in less memory, and
**it writes much slower than NestJS and somewhat slower than Laravel**, because in BLOK a route with
a write is already a durable run.

## Results, 2026-12-21

One GitHub-hosted runner (4 vCPUs of an Intel Xeon 6975P-C, 16 GB), one contender after the other in
the same job. BLOK 3.0.0-beta.11, NestJS 12 on Fastify, Laravel 13 on Octane with FrankenPHP,
Temporal 1.29.7, Inngest 1.59.0, Node.js 24, Postgres 17.

### The API

`GET /orders/:id` reads a row by primary key; `POST /orders` checks the body and inserts one.

| | BLOK | NestJS | Laravel |
|---|---|---|---|
| GET, 50 connections, requests/s | 10,690 | **14,172** | 1,706 |
| GET, 50 connections, p50 / p99 (ms) | 4.5 / 7.5 | **3.5 / 6.4** | 28.5 / 40.6 |
| GET, 1 connection, p50 / p99 (ms) | 0.19 / 1.21 | **0.17 / 0.81** | 1.02 / 4.42 |
| POST, 50 connections, requests/s | 1,113 | **9,274** | 1,470 |
| POST, 50 connections, p50 / p99 (ms) | 43.6 / 70.5 | **5.3 / 8.2** | 33.3 / 45.6 |
| POST, 1 connection, p50 / p99 (ms) | 1.28 / 5.36 | **0.30 / 1.16** | 1.24 / 4.43 |
| Memory at rest (MiB) | **9** | 58 | 95 |
| Memory after the load (MiB) | **51** | 182 | 93 |
| Lines of code | **33** | 60 | 37 |

**Why BLOK's POST is slower.** NestJS and Laravel send one `INSERT`. In BLOK the write makes the
request a durable run: it is recorded before and after the step, so a crash in the middle is resumed
and the effect is not repeated. Those are more commits on the one CPU Postgres has here.

### The durable workflow

`POST /checkout` reserves an order, charges it at a payment provider that takes 20 ms, and settles
it; a declined card releases the order. All three finish every order once and undo the declined one.

| | BLOK | Temporal | Inngest |
|---|---|---|---|
| Burst of 2,000: settled a second | **528** | 30 | 60 |
| Burst: request to settled, p50 / p99 (ms) | **83 / 115** | 32,299 / 57,518 | 17,242 / 31,684 |
| 20 a second: request to settled, p50 / p99 (ms) | **24 / 40** | 279 / 424 | 254 / 407 |
| Memory at rest (MiB) | **51** | 216 | 84 |
| Memory after the load (MiB) | **51** | 815 | 347 |
| Containers besides Postgres | **1** | 2 | 3 |
| Lines of code | **31** | 71 | 59 |

## What this does not say

- **Every engine runs with its defaults**, on two CPUs shared with its application, with one Postgres
  on a third. Temporal is its `auto-setup` image, meant for development; a tuned Temporal cluster on
  more machines goes far beyond these numbers. This compares one small machine, not their limits.
- **BLOK answers when the order is settled; the other two answer first and work after.** So in the
  burst Inngest accepts 1,170 requests a second (Temporal 241, BLOK 528) and queues them. BLOK's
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
which reads the times from the orders table. `.github/workflows/compare.yml` runs all five.
