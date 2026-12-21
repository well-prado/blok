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

Both read `BENCH_MESSAGES`, `BENCH_PRODUCERS`, `BENCH_CONSUMERS` and `BENCH_PAYLOAD`. Each prints
one JSON line.

## Results, 2026-12-21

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

## Next steps toward the p99 bar

1. Push wake-ups: host migration 9 (CLOUD-36, landed after these runs) sends `NOTIFY blok_wake`
   when jobs are queued and the workers `LISTEN`, so a consumer claims at once instead of after
   its poll period. The benchmark above polls on its own; rerun it with the wake-ups wired in.
2. Claim several messages in one statement (`LIMIT n`) when the backlog is deep.
3. Delete or archive acknowledged rows in batches. Every claim and ack updates a row, and dead
   index entries slow the ranked claim until autovacuum runs.
4. Run again on separate machines for the servers and the clients, then publish that table.
