# Core hardening, December 2026: workers, pools, SQLite, traces, big runs

What `blokctl serve` does under faults and load, measured on real processes, and what changed
because of it. Plane BLOK-49, BLOK-53, BLOK-54, BLOK-55 and BLOK-56.

**Machine.** One shared 4-core Xeon VM (2.1 GHz), 15 GB RAM; other builds ran on it at times, so
read differences under ~10% as noise. Release `blokctl` (`lto = "thin"`), Node.js 22.23, Bun 1.4.4,
Python 3.13, PostgreSQL 16.15 on the same VM (`max_connections=400`, `shared_buffers=256MB`).

**How to rerun.** `bench/hardening/run.sh smoke|sqlite|traces|pool|big` (header of the script for
the knobs; `pool` and `big` need `BLOK_BENCH_PG`). The load generator is
`bench/hardening/load.mjs`: closed-loop clients, each sending the next request when the last
answered, so "c=32" means 32 requests in flight. Latencies are in milliseconds. The project is
`bench/hardening/project`:

| Route | What it runs | Durable |
|---|---|---|
| `GET /ping` | `data/map@1`, no worker, no database | no |
| `GET /notes` | `db/query@1`: newest 20 notes (indexed) | no |
| `POST /notes` | `db/write@1`: one INSERT | yes |
| `POST /hold` | two steps of `perf/hold@1` (Node.js): `ctx.sql` INSERT, wait `ms`, `ctx.sql` SELECT | yes |
| `POST /hold-tx` | one `perf/hold@1` inside a `transaction` block | yes |
| `POST /each` | `perf/items@1` makes `n` items, `data/map@1` with `each` (concurrency 16), one INSERT | yes |
| `POST /blob` | `perf/blob@1` makes `kb` KB, a second step copies it, one INSERT | yes |
| `POST /deep` | `d0` calls `d1` ... calls `dN` (sub-workflows), the last makes a blob | yes |

## BLOK-49: a worker that dies or hangs mid-request

`crates/blok-cli/tests/worker_faults_e2e.rs` runs a real `blokctl serve --workers` and breaks the
worker behind a route three ways; `blok-triggers/src/local_worker/faults.rs` covers the same
faults one layer down (engine and pool), Go and Rust included.

| Runtime | `kill -9` mid-request | Throw outside the handler | Loop past `timeoutMs` 1500 | Next request |
|---|---|---|---|---|
| Node.js | 503 `worker_lost`, `Retry-After: 1`, 8 ms | 503 `worker_lost`, 12 ms | **504 `timeout`**, 1506 ms | 200 on a fresh worker |
| Bun | 503 `worker_lost`, 9 ms | 503 `worker_lost`, 14 ms | **504 `timeout`**, 1506 ms | 200 on a fresh worker |
| Python 3 | 503 `worker_lost`, 14 ms | 503 `worker_lost` (`SystemExit`), 16 ms | **504 `timeout`**, 1507 ms | 200 on a fresh worker |

A durable route whose worker dies answers `202 {"status": "retrying", "runId"}` at once, and
`--workers` finishes the run on a fresh worker (the step's `ctx.attempt` is 2), also tested.

**Bug fixed.** The loop case answered `500 {"error": "timeout", "message": "The server could not
complete the request."}`: `timeout` had no HTTP status of its own and fell into the catch-all for
failures nobody planned. It is now **504** with the node and message, like `worker_lost` is 503
(`blok-http` `default_http_status`; conformance case `http.json` updated).

**Decision: no default step timeout.** A contract without `timeoutMs` waits as long as the client
does; when the client goes away, the request is dropped and a worker that stays silent for 2 s
after that is killed (`ABANDON_GRACE`). A default would cut off legitimate long calls (an LLM, a
report), so the rule stays "set `timeoutMs` on any node that calls something slow".

**Coverage of the 13 languages.**

| Covered | How |
|---|---|
| Node.js, Bun, Python 3 | HTTP end to end (`worker_faults_e2e.rs`, runs in CI) and engine level (`faults.rs`) |
| Go, Rust | engine level (`faults.rs`, `BLOK_POLYGLOT_E2E=1`, run by the CI polyglot job) |
| Ruby, PHP, Java | not covered: toolchains are in this VM but `faults.rs` has no handler for them yet; same pool code as Python (one request per process), so the same `worker_lost` path |
| Kotlin, C#, Swift, Dart, Elixir | not covered: toolchains missing in this VM |

**Found, not fixed (worker implementation belongs to BLOK-88..94):**

1. A Node.js or Bun worker looping in one request keeps receiving new requests until the grace
   kills it: in the test, the request after the loop got 504 too, then the one after that 503.
   The pool could stop routing to a worker that holds an abandoned request. Fixed in BLOK-183.
2. Workers outlive a `serve` killed with SIGKILL: a worker spinning in a loop never reads EOF on
   stdin, so it keeps a CPU busy as an orphan (seen after a failed test run). Linux
   `PR_SET_PDEATHSIG` or a process group would end them with the host. Fixed in BLOK-182
   (`PR_SET_PDEATHSIG`).
3. A step output over the worker protocol's line limit (seen with 20 MB) fails as `worker_lost`,
   which is retryable, so a durable run retries a deterministic failure 5 times. It should be a
   non-retryable "output too large".

## BLOK-56: the Postgres pools under slow handlers, 4 replicas

`run.sh pool`: 4 replicas of `serve --workers` on one Postgres, `POST /hold` with `ms=200` (each
run: two steps of 200 ms that hold a database transaction) and `POST /hold-tx`, 10 s per load.

A durable step that writes the database runs as a transaction of its own (ADR 0027): the
connection is taken at its first `ctx.sql` write and held until the step's journal row commits
with it, so **a slow step holds a connection for as long as its node runs**. Before this change
the run journal (step rows, events, lease renewals), queues and traces drew from that same pool.

**The starvation, before.** `BLOK_DB_POOL_MAX=2`, `ms=1000`, 128 clients: **0 of 128 runs
finished**. Every client got `202 retrying` after 25 s and every run logged `lost its lease;
stopping`: the lease renewals queued behind open step transactions until each lease ran out, so
all work done was thrown away, again on the next claim. A livelock, not a slowdown.

**Fix.** BLOK's own statements (journal, leases, queues, idempotency, traces) now have a pool of
their own of `BLOK_DB_POOL_MAX / 4` connections (at least 1), beside the nodes' read-write pool
and the read-only pool, both still `BLOK_DB_POOL_MAX`. `crates/blok-store-sql/tests/pool_split.rs`
holds every node connection in an open transaction and checks a journal read still answers (it
waited before; CI runs it on the live Postgres step). Same load after: **120 of 128 finished**;
the other 8 waited more than sqlx's 30 s for a node connection (see "open" below).

A first version carved BLOK's pool out of `BLOK_DB_POOL_MAX` instead of adding it; that halved
the nodes' throughput at 2 connections (9.7 to 4.9 runs/s), so it was dropped.

Runs/s and latency, 4 replicas (`hold200`: two 200 ms steps; `hold-tx200`: one):

| `BLOK_DB_POOL_MAX` | Load | Before rps | Before p50 / p99 | After rps | After p50 / p99 |
|---|---|---|---|---|---|
| 2 | hold200 c=16 | 14.2 | 835 / 2075 | 14.6 | 818 / 2452 |
| 2 | hold200 c=64 | 12.5 | 3890 / 6611 | 14.1 | 4305 / 6554 |
| 2 | hold200 c=256 | 9.7 | 26022 / 26228 | 9.8 | 19629 / 26153 |
| 2 | hold-tx200 c=64 | 32.0 | 1662 / 3305 | 32.7 | 1660 / 3474 |
| 5 | hold200 c=16 | 32.7 | 416 / 834 | 32.7 | 413 / 810 |
| 5 | hold200 c=64 | 39.6 | 1424 / 3105 | 41.5 | 1432 / 2681 |
| 5 | hold200 c=256 | 25.0 | 10301 / 10650 | 31.8 | 6819 / 10473 |
| 5 | hold-tx200 c=64 | 87.9 | 638 / 1391 | 86.2 | 617 / 1457 |
| 10 | hold200 c=16 | 37.9 | 416 / 499 | 37.9 | 415 / 522 |
| 10 | hold200 c=64 | 83.4 | 647 / 1280 | 87.6 | 635 / 1273 |
| 10 | hold200 c=256 | 74.1 | 2701 / 6169 | 75.2 | 3753 / 5369 |
| 10 | hold-tx200 c=64 | 172.5 | 337 / 846 | 177.1 | 382 / 671 |

Every request answered 200 in all of these. Postgres connections held by the 4 replicas at the end
(`pg_stat_activity`): 13 / 25 / 45 before, 17 / 29 / 53 after.

**Limits to plan with.**

- Throughput of steps that hold a transaction is capped at
  `replicas × BLOK_DB_POOL_MAX / step seconds`: 4 × 10 / 0.2 s = 200 steps/s, 100 two-step runs/s
  (measured 75-88; 177 one-step runs/s). One replica, `ms=50`: 93 runs/s, its cap.
- A replica opens up to `2.25 × BLOK_DB_POOL_MAX` connections (nodes' read-write, read-only, and
  a quarter for BLOK); BLOK Cloud's 4 gives 9 per replica (8 before). Since BLOK-218 BLOK's share is
  half (2.5 times, 10 on BLOK Cloud), and since CLOUD-5 up to 3 times
  with `--workers` and queues whose `concurrency` adds up to it (12 on BLOK Cloud).
- Past the cap, requests queue for a connection; a node's `ctx.sql` that waits longer than 30 s
  fails. Keep slow work out of a step that writes: call the slow service in a step without
  `effects: ["db"]`, then write in the next step, so the transaction lasts milliseconds.

**Open (new issue).** That 30 s wait fails the step with the handler's undeclared `sql_error`,
which is `unexpected`: the run fails for good (500) instead of being retried, though the database
was only busy. The host knows the call never reached the database and could fail the step with a
retryable code. The same applies to a Postgres restart during a `ctx.sql` call.

## BLOK-54: `serve` on SQLite under concurrency

`run.sh sqlite`: one replica, `.blok/bench.sqlite`, 8 s per load.

| Route | c=1 | c=8 | c=32 | c=128 | c=256 |
|---|---|---|---|---|---|
| ping, rps (p99) | 5215 (0.6) | 14661 (2.6) | 25665 (3.8) | 35192 (8.8) | 31211 (14.2) |
| list, rps (p99) | 1632 (2.0) | 2587 (6.7) | 2501 (19.3) | 2480 (384) | 2981 (194) |
| create, rps (p99) | 710 (7.1) | 679 (20.8) | 852 (49.9) | 827 (194) | 952 (296) |
| hold50, rps (p50) | 9.1 (109) | 9.4 (852) | 9.4 (3420) | 9.4 (13600) | 9.4 (27122) |
| hold-tx50 c=32, rps (p50) | | | 18.7 (1714) | | |

Postgres, one replica, same routes (`BLOK_DB_POOL_MAX` 10): list 9363 / 7601 / 7518 rps at c=8 /
32 / 128, create 1135 / 1118 / 1028, hold50 70 / 93 / 94.

What the numbers say:

- SQLite's store keeps **one connection**, so database work runs one statement or one transaction
  at a time: reads level off at about **2,500/s** and durable writes at about **850 runs/s**,
  whatever the concurrency; more clients only add latency. No request failed at any concurrency.
- **A durable step that writes holds that one connection from its first write to its end**, so
  slow steps run strictly one at a time across the whole server: `hold50` (two 50 ms steps) stays
  at 9.4 runs/s from 1 client to 256, while Postgres scales it to its pool (93 runs/s). A
  `transaction` block does the same.
- 45,000 runs left a 470 MB file (journal, run history, traces): plan disk, and the 30-day
  retention of `--workers`.

**When to switch to Postgres** (`serve` on SQLite now says so on its `Store:` line): as soon as you run more than
one replica (SQLite is one file on one machine), when a durable step that writes the database
waits on anything slow (an HTTP call, a sleep, an LLM) and more than one such run can be in flight,
or past ~500 durable runs/s or ~2,000 reads/s. Below that, SQLite on one replica is fine.

## BLOK-55: the trace writer's 10 ms window

`run.sh traces` on SQLite: half the clients create (durable), half list, 10 s; two rounds of each
build variant. The variants were made with a temporary environment switch in a benchmark build
(not committed): window 10 ms (today), 0 ms, 50 ms, and traces off.

| Variant | mixed list c=8 rps | mixed create c=8 rps | mixed list c=32 rps | mixed create c=32 rps | list alone c=8 rps (p99) |
|---|---|---|---|---|---|
| 10 ms (today) | 1617 / 1565 | 345 / 331 | 1712 / 1568 | 346 / 316 | 3271 (4.8) / 3349 (4.7) |
| 0 ms | 1705 / 1710 | 343 / 344 | 1895 / 1844 | 379 / 370 | 2660 (8.0) / 2856 (7.9) |
| 50 ms | 1606 / 1624 | 337 / 345 | 1670 / 1604 | 341 / 326 | 3284 (11.4) / 3144 (11.7) |
| off | 1880 / 1771 | 397 / 375 | 1871 / 1855 | 380 / 377 | 4154 (2.9) / 3935 (3.3) |

**Decision: keep the 10 ms window.** Its length barely matters under mixed load (0 ms is within
5-10% of 10 ms, and worse for reads alone, where a write per run takes the connection more often;
50 ms raises p99). What costs is writing traces at all: on SQLite, where the trace writer takes
the one connection, run history costs 10-15% of mixed throughput and about 20% of a cheap read
route's (3,300 vs 4,100 rps); the "+0.6 ms on list" is that. On Postgres the writer uses BLOK's
own pool and commits with `synchronous_commit = off`. A switch to sample or turn off run history
in production is a fair follow-up (new issue); nothing is broken.

## BLOK-53: big workflows

`run.sh big` on Postgres (one replica), one request at a time; peak RSS is `serve` plus its
workers.

| Run | Answer | Time | Peak RSS | Journal |
|---|---|---|---|---|
| idle | | | 32 MB | |
| `each` 1,000 items | 200 | 0.24 s | 83 MB | 1,002 rows, 68 KB |
| `each` 10,000 items | 200 | 1.7 s | 145 MB | 10,002 rows, 734 KB |
| `each` 50,000 items | 200 | 19.5 s | 431 MB | 50,002 rows, 3.9 MB |
| 1 MB step output, 2 steps | 200 | 0.06 s | 143 MB | 3 rows, 2 MB |
| 5 MB step output, 2 steps | 200 | 0.23 s | 219 MB | 3 rows, 10 MB |
| 20 MB step output | 202, retried | | 506 MB | none: `worker_lost`, see BLOK-49 item 3 |
| 20 nested sub-workflows | 200 | 0.06 s | 193 MB | 2 rows |
| 40 nested sub-workflows | **server aborted** | | | stack overflow |

On SQLite: `each` 10,000 in about 1 s, 20,000 in 2.3 s, 40,000 in 8.7 s; 5 MB output 0.4 s.

**Bug fixed: deep sub-workflow chains crashed the server.** Each nested call keeps its caller's
futures on the thread's stack (about 55 KB a level in a release build); around 40 levels
overflowed the 2 MiB tokio worker stack and the process aborted (`fatal runtime error: stack
overflow`), taking every other request with it. The engine now fails a call nested deeper than
**16** with `workflow_too_deep` (that run only), and `blokctl` gives its runtime threads 8 MiB.
Measured after: 16 levels answer 200, 17 and 40 answer 500 `workflow_too_deep`, the server stays
up. `blok-engine/tests/workflow_step.rs` runs the 16-deep chain and checks the 17th fails.

**Open (new issues).**

- `each` time grows faster than its item count past ~20,000 (10k: 1.7 s, 50k: 19.5 s on
  Postgres); memory is about 8 KB per item while the run lasts. Below 10,000 items it is linear.
  Batch with `data/chunk@1` and `each` over the chunks for bigger lists.
- An `each` over 50,000 items overflowed the trace writer's 50,000-row queue (`dropped 4 trace
  rows`), by design; the run itself was intact.
- `blokctl check` could refuse a chain deeper than 16 before it runs (today the run fails).
