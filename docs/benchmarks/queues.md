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

Same machine (4 vCPU), Postgres 16 (`fsync` and `synchronous_commit` on), 10,000 messages of 256
bytes from 4 producers, a fresh database per run with a 2,000-message warm-up and an `ANALYZE`
first, two runs per row. RabbitMQ is not installed on this machine (no `rabbitmq-server`, no image
pulled), so its column repeats the numbers measured earlier the same day (tables above). The
in-process ("library") column was run again in this session at 1,000 and 2,000 msg/s and flood
(500 msg/s is from the table above); it is close to the earlier runs, a little slower at 1,000.

| Rate (msg/s) | RabbitMQ p99 (ms) | Library p99 (ms) | `serve`, `BLOK_DB_POOL_MAX=10` (default): msg/s, p50 / p99 (ms) | `serve`, `BLOK_DB_POOL_MAX=32`: msg/s, p50 / p99 (ms) |
|---|---|---|---|---|
| 500 | 3.6–4.0 | 4.5–4.7 | 500, 2.3–2.4 / 6.4–7.2 | 500, 2.1–2.2 / 5.3–5.9 |
| 1,000 | 3.2–3.4 | 6.4–6.8 | 833–858 (falls behind), 750–920 / 1,680–1,970 | 1,000, 2.7–3.1 / 8.9–10.8 |
| 2,000 | 3.6–3.8 | 7.5–10.8 | 871–907 (falls behind), seconds | 1,284–1,425 (falls behind), seconds |
| flood | 3.5–3.8 (2,316–2,430 msg/s) | 17–19 (2,564–2,610 msg/s) | 846–855 msg/s | 1,445–1,497 msg/s |

- **Throughput: fails by default, passes when tuned.** With the default pool, `serve` reaches
  about 850 msg/s, 35% to 37% of RabbitMQ, under the 50% bar. With `BLOK_DB_POOL_MAX=32` it reaches
  about 1,450 to 1,500 msg/s, 60% to 65%.
- **p99 at a fixed rate: passes at 500 msg/s only.** 1.3× to 2.0× RabbitMQ's at 500 msg/s (the
  default pool is at the edge), 2.6× to 3.4× at 1,000 msg/s with the larger pool, and `serve`
  cannot keep up with 2,000 msg/s on this machine.
- **Why the default pool caps it:** `serve` gives BLOK's own statements (claims, journal,
  acknowledgements) a pool of a quarter of `BLOK_DB_POOL_MAX`, 2 connections by default (1 on BLOK
  Cloud, where it is 4). A queue running 8 jobs at once queues their 5 statements each on those 2
  connections. With 8 connections (`BLOK_DB_POOL_MAX=32`) the queue keeps up with 1,000 msg/s.
- **Why `serve` stays below the library even with more connections:** each job commits 4
  durable writes on the consumer side (claim, run row, step, acknowledgement) where the library
  commits 2, and `BLOK_DB_POOL_MAX=128` (32 connections of its own) with `concurrency: 32`
  measured the same 1,400 msg/s, so neither
  the pool nor the queue's concurrency is the limit there. Postgres was not CPU-bound (about 60%
  idle); its sessions waited mostly on WAL writes and flushes.
- **The wake-up works:** at 500 msg/s the median is 2.1 to 2.4 ms with the 1 s poll as the only
  fallback, so `NOTIFY blok_wake` is what wakes the workers.

What was tried and left out:

- **Claiming several messages in one statement** (`UPDATE … WHERE id = ANY(ARRAY(SELECT … FOR
  UPDATE SKIP LOCKED LIMIT n))`, one claim for all of a queue's free slots). It measured the same as
  one claim per slot (2,000 msg/s with `BLOK_DB_POOL_MAX=32`: 1,511–1,536 msg/s without it,
  1,523 with it; flood 1,444 against 1,419), because a slot frees one job at a time, so it was
  not kept.
- **Deleting acknowledged rows** would make the same id queue again: `queue/enqueue@1` relies on
  the `completed` row to queue an id once. The ranked index already leaves completed rows out
  (`WHERE status <> 'completed'`), so they do not slow the claim.
- **A fresh table's plan:** on a database whose `blok_dispatch` has no statistics yet (the first
  minute, before autovacuum's first `ANALYZE`), Postgres sorts the whole backlog on every claim
  instead of reading `blok_dispatch_ranked` in order, and a burst then takes seconds. With any
  statistics, even taken while the queue was empty of pending rows, the claim reads the index in
  order. The runs above warm up and `ANALYZE` first so they measure the steady state.

## Next steps toward the bars

1. Size BLOK's own pool by the queues it serves (at least each queue's `concurrency` plus the run
   claimer), not a quarter of `BLOK_DB_POOL_MAX`; on BLOK Cloud that needs the Postgres connection
   budget per replica checked first.
2. Cut the durable writes per job: journal a job's run only when its workflow is durable
   (a `data/map@1` job needs no replay), or write the run row and its acknowledgement in one
   transaction.
3. `ANALYZE blok_dispatch` once a fresh table has a backlog, or plan the claim so it does not
   depend on statistics.
4. Run again on separate machines for the servers and the clients, then publish that table.
