# Streams: the file-segment tier against Kafka (CLOUD-9)

ADR 0021 (BLOK Cloud repository) sets the streams' bar: the database tier (CLOUD-8) publishes
its numbers with no bar, and the file-segment tier (CLOUD-9) must reach at least 50% of Kafka's
throughput at the same durability.

## How it runs

`scripts/bench/streams_vs_kafka.sh` runs every system on one machine, one after another:

- **BLOK:** `crates/blok-store-sql/examples/stream_bench.rs`, one partition, 1,000,000 records
  of 100 bytes written to segment files in batches of 1,000, then read back by offset 1,000 at a
  time. It runs twice: `BENCH_FSYNC=never` (the OS writes the pages) and `BENCH_FSYNC=always` (one
  `fdatasync` per batch). It then measures the database path: `db_append` (`stream/append@1`,
  one record per transaction), `tier_out` (the older half moved from the database into segments),
  `spanning_read` (all of them read by offset across both tiers) and `db_append_batch`
  (`stream/append-batch@1`, 500,000 records, 1,000 per transaction).
- **Kafka 3.9.1:** one KRaft node (broker and controller in one JVM, Java 21), a topic with one
  partition and replication factor 1, `kafka-producer-perf-test` (1,000,000 records of 100 bytes,
  `linger.ms=5`, `batch.size=131072`) and `kafka-consumer-perf-test`. It runs twice: the
  broker's default (no fsync; Kafka relies on replicas) and `flush.messages=1` (an fsync after
  every append the broker makes).
- **Redpanda 25.1.1:** one node in docker on the host network (`--smp 2 --memory 2G`), driven by
  the same Kafka tools with the same settings, at `acks=1` (no fsync before the answer) and
  `acks=all` (Redpanda fsyncs before it answers).

```sh
BENCH_DSN=postgres://user@127.0.0.1:5432/db KAFKA_HOME=/path/to/kafka_2.13-3.9.1 \
  scripts/bench/streams_vs_kafka.sh
```

Without `KAFKA_HOME` (or `java`) the script measures BLOK alone, without docker it leaves
Redpanda out, and without `BENCH_DSN` BLOK's database half runs on SQLite.

## Results on 3.0.0-beta.43, 2026-12-27

A 4-vCPU cloud container (Xeon 2.30 GHz); servers and clients all on it, Postgres 16, two runs of 1,000,000 records of 100 bytes:

| Records a second | BLOK, in-process | Kafka 3.9.1 | Redpanda 25.1.1 |
|---|---|---|---|
| Write, no fsync | 3,198,000 to 3,264,000 | 610,000 to 611,000 | 839,000 to 863,000 |
| Write, fsync | 1,772,000 to 1,871,000 | 587,000 | 689,000 to 788,000 |
| Read, no fsync | 4,271,000 to 4,272,000 | 1,054,000 to 1,105,000 | 1,372,000 to 1,441,000 |
| Read, fsync | 4,274,000 to 4,293,000 | 1,502,000 to 1,534,000 | 1,764,000 to 1,795,000 |

**This table is about the file format, not about who is faster.** BLOK's side is a function call in one process; the others answer a client over
TCP. What a producer of BLOK gets is this, through Postgres:

| Path | Records a second | Of one Kafka producer with fsync |
|---|---|---|
| `stream/append@1`, one record a commit | 1,390 to 1,420 | 0.2% |
| `stream/append-batch@1`, 1,000 a commit, one producer | 93,000 to 96,000 | 16% |
| `tier_out` | 94,000 to 300,000 | |
| `spanning_read` | 452,000 to 1,165,000 | |

So **Kafka takes about six times what one BLOK producer writes.** Streams of BLOK are for an app that already has a Postgres and does not
want a broker, below about 90,000 records a second. The last two rows were slower in the second run, on a database that had grown.

## Results, 2026-12-21

A 4-vCPU cloud container; the servers, their clients and BLOK all ran on it. Ranges are over
two or three runs.

### The file-segment tier against Kafka and Redpanda

| Durability | BLOK segment write (rec/s) | Kafka produce (rec/s) | Redpanda produce (rec/s) |
|---|---|---|---|
| No fsync | 1,530,000 to 2,440,000 | 352,000 to 449,000 | 528,000 to 656,000 |
| fsync per batch / per broker append | 835,000 to 1,064,000 | 336,000 to 407,000 | 391,000 to 479,000 |

| Durability | BLOK segment read (rec/s) | Kafka consume (rec/s) | Redpanda consume (rec/s) |
|---|---|---|---|
| No fsync | 2,000,000 to 2,430,000 | 626,000 to 762,000 | 829,000 to 968,000 |
| fsync | 2,050,000 to 2,550,000 | 888,000 to 926,000 | 896,000 to 1,089,000 |

**The 50% bar for the file tier passes against both, with a caveat that matters.** The BLOK
numbers are the tier's own write and read in-process: no network, no protocol, no client. Kafka's
and Redpanda's are a producer and a consumer in other processes talking to the broker over
loopback TCP. The comparison says the segment format, its CRCs, its index and its fsync policy are
not the bottleneck; it does not say a BLOK producer outruns a Kafka producer. It does not:

### BLOK's producer path (the database, no bar)

Every record enters through the database: the tier only takes records the database no longer
keeps. Records of 100 bytes:

| Path | Postgres 16 (local, `fsync = on`) | SQLite (file, WAL) |
|---|---|---|
| `stream/append@1`, one producer | 770 to 900 rec/s | 2,500 to 7,500 rec/s |
| `stream/append-batch@1`, one producer, 1,000 per batch | 55,000 to 63,000 rec/s | 21,000 rec/s |
| `stream/append-batch@1`, four producers on four partitions | 138,000 to 148,000 rec/s | not measured |
| `tier_out` | 81,000 to 132,000 rec/s | 60,000 to 170,000 rec/s |
| `spanning_read` | 411,000 to 586,000 rec/s | 3,400,000 rec/s (all from cache) |

- **A producer of BLOK streams stays below Kafka.** With the same durability (an fsync per
  batch), one batching producer reaches 14% to 19% of one Kafka producer, and four producers on four
  partitions 34% to 44% of Kafka's single producer. One record per step (`stream/append@1`) is
  bounded by one commit each, under 1%.
- **Batching is what matters:** 1,000 records per commit is about 60 times one record per commit.
- **The mover keeps up with one producer, not with four:** it moves 81,000 to 132,000 records per
  second out of Postgres, more than one batching producer writes but less than four do, so under a flood that
  lasts, the database part grows past `BLOK_STREAM_TIER_KEEP_RECORDS` until the flood ends.

## What these numbers do not cover

- Latency (p99) was not compared: the producers above flood.
- One machine and no replication on any side. Separate machines for servers and clients would
  give Kafka and Redpanda more CPU than they had here.
- The bench calls the engine's append directly; a workflow step adds its own cost per batch.
- The cloud disk's `fdatasync` is fast (about 0.5 ms per batch here); on a slower disk the
  `always` policy costs more, and `BLOK_STREAM_FSYNC=200ms` bounds it.
