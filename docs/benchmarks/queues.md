# Queues: BLOK queue model 2 against RabbitMQ (CLOUD-5)

The benchmark ADR 0051 (BLOK Cloud repository) asks of queue model 2: durable publish-to-ack
throughput and end-to-end p99, on the same machine and with the same durability as RabbitMQ
quorum queues. The bar is at least 50% of RabbitMQ's throughput, with a p99 at most twice its own.

## How it runs

- **BLOK:** `crates/blok-store-sql/examples/queue_bench.rs` on Postgres 16 (`synchronous_commit =
  on`, `fsync = on`). Each producer commits one message per transaction (a durable publish). Each
  consumer claims one message with the ranked `FOR UPDATE SKIP LOCKED` claim and acknowledges it.
  When it finds nothing, it polls again after 1 ms.

  ```sh
  BENCH_DSN=postgres://user@127.0.0.1:5432/db BLOK_DB_POOL_MAX=64 \
    cargo run --release -p blok-store-sql --example queue_bench
  ```

- **RabbitMQ:** `scripts/bench/rabbitmq_queue_bench.py` on RabbitMQ 4 (`rabbitmq:4` image, one node).
  It uses a quorum queue, persistent messages and one publisher confirm per message. Consumers ack
  by hand with prefetch 1. Producers and consumers run in separate processes, so the Python client
  is not the bottleneck.

  ```sh
  docker run -d -p 5672:5672 rabbitmq:4
  pip install pika && python3 scripts/bench/rabbitmq_queue_bench.py
  ```

Both read `BENCH_MESSAGES`, `BENCH_PRODUCERS`, `BENCH_CONSUMERS`, `BENCH_PAYLOAD` and `BENCH_RATE`
(0 floods the queue; N paces the producers to N messages per second in total). Each prints one
JSON line.

## Results on 3.0.0-beta.43, 2026-12-27

What an app runs, `blokctl serve --workers` (see [the real worker](#the-real-worker-blokctl-serve---workers-2026-12-21)), against RabbitMQ 4 with a
quorum queue. A 4-vCPU cloud container (Xeon 2.30 GHz), Postgres 16, 4 producers, 8 consumers, 256 bytes, three runs each, one system at a time. 5,000 jobs at 500 a second for BLOK,
10,000 in every other case:

| Rate (msg/s) | RabbitMQ: p50 / p99 (ms) | `serve`: p50 / p99 (ms) |
|---|---|---|
| 500 | 1.1 to 1.2 / 1.9 to 2.1 | 1.8 to 2.0 / 3.6 to 4.5 |
| 1,000 | 1.0 / 1.8 to 2.4 | 1.5 to 1.7 / 3.9 to 4.4 |
| 2,000 | 1.0 / 2.0 to 2.5 | 2.8 to 4.0 / 25 to 35 |
| flood | 3,989 to 4,083 msg/s | 2,367 to 2,607 msg/s |

- **Throughput passes the bar:** 59% to 65% of RabbitMQ's.
- **The p99 is about twice RabbitMQ's up to 1,000 msg/s, at the bar and not under it, and over ten times at 2,000.** RabbitMQ was faster here than on
  2026-12-21, while BLOK stayed where it was.
- The two do not do the same work: each BLOK job is a run with its record in Postgres, which a retry replays. The latency of BLOK ends when the
  row says `completed`; RabbitMQ's when the consumer has the message.

## Results at full speed (closed loop), 2026-12-21

The machine was a 4-vCPU cloud container. Postgres, RabbitMQ and the clients all ran on it. The
load was 10,000 messages of 256 bytes, 4 producers and 8 consumers. Each system ran on a fresh
database or queue.

| System | Throughput (msg/s) | p50 (ms) | p99 (ms) |
|---|---|---|---|
| RabbitMQ 4, quorum queue, confirms, manual ack | 2,316 to 2,430 | 1.8 | 3.5 to 3.8 |
| BLOK queue model 2, Postgres 16 | 2,201 to 2,681 | 9 to 82 | 21 to 143 |

- **Throughput: passes.** BLOK reaches about 90% to 115% of RabbitMQ, well above the 50% bar.
- **p99: fails.** BLOK's p99 is 6 to 40 times RabbitMQ's, far above the 2× bar. RabbitMQ pushes a
  message to a waiting consumer. A BLOK consumer has to come back and claim it. When consumers fall
  slightly behind, the backlog's wait goes straight into the p99. With 4 consumers instead of 8,
  BLOK's p99 reached seconds.
- **Run-to-run noise is large:** the clients share 4 vCPUs with both servers.
- **The real worker reacts differently:** `blokctl serve --workers` polls an empty queue every
  `--poll-ms` (1 s by default) and wakes on `NOTIFY blok_wake` in between. Its own table is below.

## Results at a fixed rate (open loop), 2026-12-21

The flood above measures how long a message waits in a backlog. A queue in production runs below
its capacity, so the p99 bar is better read at a fixed rate. Same machine and load (10,000
messages, 4 producers, 8 consumers), with `BENCH_RATE` set and two runs per system and rate:

| Rate (msg/s) | RabbitMQ p50 / p99 (ms) | BLOK p50 / p99 (ms) | BLOK p99 ÷ RabbitMQ p99 |
|---|---|---|---|
| 500 | 1.7–1.8 / 3.6–4.0 | 1.4–1.6 / 4.5–4.7 | 1.2× to 1.3× |
| 1,000 | 1.6 / 3.2–3.4 | 1.7 / 4.3 | 1.3× to 1.4× |
| 2,000 | 1.5 / 3.6–3.8 | 3.1–4.0 / 7.0–7.9 | 1.9× to 2.2× |

- **p99 at a fixed rate: passes up to 1,000 msg/s, and is at the bar at 2,000 msg/s.** At 2,000
  msg/s BLOK runs near the capacity measured above, so its backlog starts to show again.
- Both systems kept up with every rate (throughput equal to the rate).
- The consumers here poll an empty queue every 1 ms. `blokctl serve --workers` instead wakes on
  `NOTIFY blok_wake` (host migration 9, CLOUD-36): see the next section.

## The real worker: `blokctl serve --workers`, 2026-12-21

The tables above call the queue store from the bench process. This one measures what an app runs:
`scripts/bench/serve_queue_bench.sh` starts `blokctl serve --workers` on Postgres with one
dead-letter queue (`concurrency: 8`, like the 8 consumers above) whose workflow is one
`data/map@1` step. `queue_bench` with `BENCH_CONSUMERS=0` only publishes; a bench trigger on
`blok_dispatch` stamps each acknowledgement with `clock_timestamp()`, so the latency runs from the
publish to the row turning `completed`. Each job goes through the whole host path: the `NOTIFY`
wake-up, the ranked claim, the run (its row in `blok_runs` and its step in `blok_run_steps`, since a
job's run is journaled so a retry replays it), the trace and the acknowledgement.

```sh
BENCH_PG=postgres://user@127.0.0.1:5432 BENCH_RATE=1000 scripts/bench/serve_queue_bench.sh
```

A 4-vCPU cloud container, Postgres 16 (`fsync` and `synchronous_commit` on), RabbitMQ 4 in docker
on the host network, 10,000 messages of 256 bytes from 4 producers, a fresh database per run with a
2,000-message warm-up and an `ANALYZE` first. Default settings (`BLOK_DB_POOL_MAX=10`). Three runs
of `serve` and two of RabbitMQ per rate, one system at a time:

| Rate (msg/s) | RabbitMQ: msg/s, p50 / p99 (ms) | `serve`: msg/s, p50 / p99 (ms) | `serve` before this change |
|---|---|---|---|
| 500 | 500, 1.5–1.6 / 3.4–3.8 | 500, 1.4–1.6 / 3.3–5.2 | 500, 2.0 / 4.5 |
| 1,000 | 1,000, 1.3–1.4 / 2.6–2.9 | 1,000, 1.4–1.5 / 3.4–8.8 | 1,000, 3.4–4.3 / 32 |
| 2,000 | 2,000, 1.1 / 2.4–2.7 | 2,000, 2.1–2.3 / 7.9–20 | about 1,000 (falls behind), seconds |
| flood | 3,590–3,650 | 2,510–2,580 | 810–990 |

- **Throughput: passes by default.** `serve` reaches 69% to 72% of RabbitMQ on default
  settings, over the 50% bar. It was under 30% before.
- **p99 at a fixed rate: passes at 500 msg/s, not reliably at 1,000, fails at 2,000.** At most 1.5×
  RabbitMQ's at 500 msg/s. At 1,000 the three runs gave 1.2× to 3.4× (four earlier runs of the same build gave
  3.0, 4.9, 7.5 and 21.7 ms). At 2,000 it is 3× to 9×, though `serve` now keeps up with the rate.

What changed (CLOUD-5):

- **BLOK's own pool grows with the workers.** It was a quarter of `BLOK_DB_POOL_MAX` (2 connections by
  default), so 8 jobs queued their statements on 2 connections. Under `--workers` it now has one connection per
  job the queues run at a time and per stream partition, plus one for the run claimer, never more
  than `BLOK_DB_POOL_MAX`.
- **One disk flush per job instead of four.** The claim, the start of the job's run and the
  acknowledgement commit with `synchronous_commit = off`. The commits that matter still wait for the disk: the
  record that a step with effects started, a step's result and the end of the run. Postgres writes its
  log in order, so each of those flushes everything before it. A crash of Postgres can
  lose only the last instant of the other three: the job is delivered again, and a run that had finished
  replays its result instead of running its steps again. `resilience_queue_kill` crashes Postgres four times under 300
  jobs and checks that none is lost or charged twice.
- **A new `blok_dispatch` gets its statistics within 5 seconds** of holding rows. Without any,
  Postgres sorts the whole backlog on every claim: a burst on a fresh database ran at about 100 jobs per second
  until autovacuum reached the table, and at about 2,000 per second from the `ANALYZE` on. This applies to
  queues with `deadLetter`.

## A job wakes its own queue (BLOK-392), 2026-12-26

A wake-up named no queue, so each job made every queue's loop on every replica try a claim, and the replica that queued it tried
twice: once as it queued the job, once more as it heard its own `NOTIFY`. The announcement now names the queue and who sent it. Two
`serve --workers` replicas with 6 dead-letter queues (`concurrency: 8`), 300 jobs sent to one of them by an http route, claims
counted by `pg_stat_statements`, two runs each:

| | Claims | Postgres time in them |
|---|---|---|
| 3.0.0-beta.37 | 4,648 and 4,514 (15 per job) | 244 and 242 ms |
| Now | 498 and 512 (1.7 per job) | 74 and 65 ms |

## Claiming side by side (CLOUD-221), 2026-12-21

`serve --workers` had one loop per queue that claimed one message at a time, and claimed again after
every job even when the queue had just been empty. Now, on a queue with `deadLetter`, a claim takes
as many messages as there are free slots, a claim that found the queue empty is repeated only at a
wake-up or a poll, and during a backlog each slot claims its own next job. Measured on 3.0.0-beta.12;
beta.13 also saves a statement per run (BLOK-218), which these numbers do not include.

**With Postgres across a network** this lifts a queue's ceiling, which was one claim per round trip
whatever its `concurrency`. `serve` reached Postgres through a proxy that made `SELECT 1` take 2.6 ms; 4,000 messages,
published directly, `BLOK_DB_POOL_MAX=20`, three runs each, before and after in turn:

| `concurrency` | Offered (msg/s) | Before: msg/s | After: msg/s |
|---|---|---|---|
| 8 | 1,000 | 279–282 | 282–284 (each job's own round trips are the limit) |
| 16 | 500 | 337–340, falls behind | 499, p99 21–32 ms |
| 16 | 1,000 | 337–339 | 616–635 |

**On one machine** (the setup of the table above, 20,000 messages, before and after in turn) it saves
some CPU, and does not reach the p99 bar at 2,000 msg/s:

| Rate (msg/s) | RabbitMQ p99 (ms) | Before p99 (ms) | After p99 (ms) | CPU per job, before → after |
|---|---|---|---|---|
| 1,000 (four runs) | 3.2 | 3.7–4.9 | 3.6–5.8 | 1.87–2.08 → 1.72–1.98 ms |
| 2,000 (three runs) | 3.2 | 14–96 | 9–33 | 1.49–1.60 → 1.46–1.50 ms |

- **1,000 msg/s: passes** (1.1× to 1.8× RabbitMQ), before and after: no p99 gain shows over the noise.
- **2,000 msg/s: fails** (3× to 10×; shorter 10,000-message runs went from 6.6 to 269 ms). At
  1.5 ms of CPU per job the whole machine, producers and Postgres included, is about 75% busy, and
  any hiccup becomes a queue. RabbitMQ costs 1.25 ms per message there, clients included.
- **What the rest of the time is:** the record of each job's run. The queue alone (claim and
  acknowledge, `queue_bench` with its own consumers) gives a p99 of 3.4–3.8 ms at 2,000 msg/s. A
  build that kept no run record for a workflow without effects gave 3.4–3.8 ms in five runs out of
  five (1.1× to 1.2×), at 1.0–1.2 ms per job. That is not in BLOK: a job's run is recorded on
  purpose, so a retry replays its finished steps, and jobs with effects need the record anyway.

What was tried and left out:

- **Acknowledging several messages in one statement** (the ones that finish while another
  acknowledgement is being written go together). No gain at 2,000 msg/s, and 1,950–2,140 msg/s
  against 2,410–2,620 in a flood.
- **Deleting acknowledged rows** would make the same id queue again: `queue/enqueue@1` relies on
  the `completed` row to queue an id once. The ranked index already leaves completed rows out
  (`WHERE status <> 'completed'`), so they do not slow the claim.

## Next steps toward the bars

1. The p99 at 2,000 msg/s: fewer statements for the record of a job's run (see CLOUD-221 above).
2. Run again on separate machines for the servers and the clients, then publish that table.
