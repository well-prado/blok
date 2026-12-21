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
  3.0, 4.9, 7.5 and 21.7 ms). At 2,000 it is 3× to 8×, though `serve` now keeps up with the rate.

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

What was tried and left out:

- **Claiming several messages in one statement** (`UPDATE … WHERE id = ANY(ARRAY(SELECT … FOR
  UPDATE SKIP LOCKED LIMIT n))`, one claim for all of a queue's free slots). It measured the same as
  one claim per slot (2,000 msg/s with `BLOK_DB_POOL_MAX=32`: 1,511–1,536 msg/s without it,
  1,523 with it; flood 1,444 against 1,419), because a slot frees one job at a time, so it was
  not kept.
- **Deleting acknowledged rows** would make the same id queue again: `queue/enqueue@1` relies on
  the `completed` row to queue an id once. The ranked index already leaves completed rows out
  (`WHERE status <> 'completed'`), so they do not slow the claim.

## Next steps toward the bars

1. The p99 at 1,000 msg/s and up: find what stalls the slowest jobs (checkpoints and autovacuum share
   the disk here).
2. Run again on separate machines for the servers and the clients, then publish that table.
