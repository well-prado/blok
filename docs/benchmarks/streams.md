# Streams: the file-segment tier against Kafka (CLOUD-9)

ADR 0021 (BLOK Cloud repository) sets the streams' bar: the database tier (CLOUD-8) publishes
its numbers with no bar, and the file-segment tier (CLOUD-9) must reach at least 50% of Kafka's
throughput at the same durability.

## How it runs

`scripts/bench/streams_vs_kafka.sh` runs both halves on one machine:

- **BLOK:** `crates/blok-store-sql/examples/stream_bench.rs`, one partition, 1,000,000 records
  of 100 bytes written to segment files in batches of 1,000, then read back by offset 1,000 at a
  time. It runs twice: `BENCH_FSYNC=never` (the OS writes the pages) and `BENCH_FSYNC=always` (one
  `fdatasync` per batch). It then measures the database path on 20,000 records: `db_append` (what
  `stream/append@1` does, one record per transaction), `tier_out` (the older half moved from the
  database into segments) and `spanning_read` (all 20,000 read by offset across both tiers).
- **Kafka 3.9.1:** one KRaft node (broker and controller in one JVM, Java 21), a topic with one
  partition and replication factor 1, `kafka-producer-perf-test` (1,000,000 records of 100 bytes,
  `acks=1`, `linger.ms=5`, `batch.size=131072`) and `kafka-consumer-perf-test`. It runs twice: the
  broker's default (no fsync; Kafka relies on replicas) and `flush.messages=1` (an fsync after
  every append the broker makes).

```sh
KAFKA_HOME=/path/to/kafka_2.13-3.9.1 scripts/bench/streams_vs_kafka.sh
# BLOK's database path on Postgres instead of SQLite:
BENCH_DSN=postgres://user@127.0.0.1:5432/db cargo run --release -p blok-store-sql --example stream_bench
```

Without `KAFKA_HOME` (or `java`) the script measures BLOK alone and says Kafka was not measured.

## Results, 2026-12-21

A 4-vCPU cloud container; Kafka, its clients and BLOK all ran on it. Two runs each.

### The file-segment tier against Kafka

| Durability | BLOK segment write (rec/s) | Kafka produce (rec/s) | BLOK ÷ Kafka |
|---|---|---|---|
| No fsync (OS page cache) | 2,670,000 to 2,750,000 | 311,000 to 331,000 | about 8× |
| fsync per batch / per broker append | 1,170,000 to 1,190,000 | 278,000 to 319,000 | about 4× |

| Durability | BLOK segment read (rec/s) | Kafka consume (rec/s) | BLOK ÷ Kafka |
|---|---|---|---|
| No fsync | 3,610,000 to 3,630,000 | 591,000 to 845,000 | about 4× to 6× |
| fsync | 3,480,000 to 3,540,000 | 579,000 to 763,000 | about 4.5× to 6× |

**The 50% bar for the file tier passes, with a caveat that matters.** The BLOK numbers are the
tier's own write and read in-process: no network, no protocol, no client. Kafka's are a producer
and a consumer in other JVMs talking to the broker over loopback TCP. The comparison says the
segment format, its CRCs, its index and its fsync policy are not the bottleneck; it does not say
a BLOK producer outruns a Kafka producer. It does not:

### BLOK's database path (CLOUD-8 numbers, no bar)

Every record still enters through the database: the tier only takes records the database no
longer keeps. One client, 20,000 records of 100 bytes:

| Database | `db_append` (rec/s) | `tier_out` (rec/s) | `spanning_read` (rec/s) |
|---|---|---|---|
| SQLite (file, WAL) | 2,500 to 7,500 | 60,000 to 170,000 | 3,400,000 (all from cache) |
| Postgres 16 (local, `fsync = on`) | 790 to 1,030 | 140,000 to 197,000 | 740,000 to 900,000 |

- **A producer of BLOK streams is far below Kafka.** `stream/append@1` commits one record per
  transaction, with its partition's head row locked, so one producer reaches about 1,000 records
  per second on Postgres and a few thousand on SQLite: under 1% of Kafka's producer. Batched
  appends (several records in one transaction) would be the next step; they are not built.
- **Moving and reading are not the limit:** the mover takes 140,000 to 200,000 records per second
  out of Postgres, far more than producers put in, and a consumer reads segments at millions of
  records per second.

## What these numbers do not cover

- Latency (p99) was not compared. Kafka's producer latency above is a flood's, not a fixed rate's.
- One partition, one producer, one consumer, one machine; no replication on either side.
- The cloud disk's `fdatasync` is fast (about 0.5 ms per batch here); on a slower disk the
  `always` policy costs more, and `BLOK_STREAM_FSYNC=200ms` bounds it.
- Redpanda was not measured (no container runtime was available here).
