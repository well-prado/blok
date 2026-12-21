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
- **The real worker is slower to react:** `blokctl serve --workers` polls an empty queue every
  50 ms, not every 1 ms. Its latency would be worse than this table shows until the next step lands.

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
  `NOTIFY blok_wake` (host migration 9, CLOUD-36), with a slower poll as the fallback. The Forge
  dogfood (FORGE-23) measures that real path.

## Next steps toward the p99 bar

1. Measure `serve --workers` itself, with `NOTIFY` wake-ups (CLOUD-36), at the same fixed rates.
2. Claim several messages in one statement (`LIMIT n`) when the backlog is deep.
3. Delete or archive acknowledged rows in batches. Every claim and ack updates a row, and dead
   index entries slow the ranked claim until autovacuum runs.
4. Run again on separate machines for the servers and the clients, then publish that table.
