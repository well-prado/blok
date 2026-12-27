# KV: `ctx.kv` against Redis on the same host (CLOUD-17)

ADR 0050 (BLOK Cloud repository) sets the bar for BLOK's key-value store: **p99 under 1 ms for
`get` and `set` from a node on the same host** as the database, published against Redis. A `get`
served from the process's cache and one read from the table are measured apart, and `set`
includes its commit.

## How it runs

```sh
scripts/bench/kv_bench.sh                                            # SQLite file
BENCH_DSN=postgres://user@127.0.0.1:5432/db scripts/bench/kv_bench.sh # Postgres
```

The script starts a throwaway Redis when `redis-server` is installed (no RDB, no AOF: Redis used as
a cache), runs `crates/blok-triggers/examples/kv_bench.rs`, then `redis-benchmark` with one client.
`BENCH_OPS` (default 20,000) is the number of calls per operation. Every measurement uses one
client and one call at a time.

- **store:** `SqlKv::call` in the host process: what the store itself costs.
- **node:** a Node.js handler (`kv_bench_node.mjs`) in a real persistent worker times each
  `await ctx.kv.get/set/incr(..)` with `process.hrtime`: the latency a node sees, the worker
  protocol's round trip included. The same handler then times the same calls against Redis over a
  plain RESP socket, so both sides pay the same JavaScript.
- Keys: 1,000 distinct keys for `get`/`set`, values of about 40 bytes of JSON; 100 counters for
  `incr`. The cache is filled once after the writes, so `get (cache)` measures hits.

## Results on 3.0.0-beta.43, 2026-12-27

A 4-vCPU cloud container (Xeon 2.30 GHz), Postgres 16, Redis 7.0 and the benchmark all on it. 8,000 calls per operation, three runs, from a node, in milliseconds:

| Operation | BLOK on Postgres p50 / p99 | BLOK on SQLite p50 / p99 | Redis 7 p50 / p99 |
|---|---|---|---|
| `get`, from the cache | 0.07 / 0.12 | 0.07 / 0.11 to 0.12 | 0.04 / 0.07 |
| `get`, from the table | 0.15 / 0.23 to 0.27 | 0.10 / 0.15 to 0.16 | (same read) |
| `set` (with its commit) | 0.32 to 0.34 / **0.71 to 0.78** | 0.10 to 0.11 / 0.18 to 0.21 | 0.04 / 0.08 to 0.09 |
| `incr` | 0.31 to 0.37 / 0.73 to 0.92 | 0.11 / 0.17 to 0.20 | 0.03 to 0.04 / 0.07 to 0.08 |

**The bar of 1 ms holds for `get` and `set`, on Postgres too.** On 2026-12-21 `set` was over it; that was another machine, so part of the
difference is the machine's. Redis is still about ten times faster on a write, and keeps nothing on disk here, while BLOK's
`set` is a commit. beta.42 gave the same numbers.

## Results, 2026-12-21

A 4-vCPU cloud container; Postgres 16 (`synchronous_commit = on`, `fsync = on`, default settings),
Redis 7.0 and the benchmark all on it. 20,000 calls per operation, two runs on Postgres. In
milliseconds.

### From a node (the bar)

| Operation | BLOK on Postgres p50 / p99 | BLOK on SQLite p50 / p99 | Redis 7 p50 / p99 |
|---|---|---|---|
| `get`, from the cache | 0.07 / **0.15 to 0.19** | 0.07 / 0.19 | 0.04 / 0.07 |
| `get`, from the table (`fresh: true`) | 0.16 to 0.18 / **0.60 to 0.94** | 0.10 / 0.22 | (same read) |
| `set` (with its commit) | 0.57 to 0.59 / **1.22 to 1.34** | 0.11 / 0.31 | 0.04 / 0.08 |
| `incr` | 0.58 to 0.60 / 1.27 to 1.32 | 0.11 / 0.22 | 0.04 / 0.07 |

`redis-benchmark -c 1` gives Redis itself, without the Node.js client: p99 0.055 ms for `GET` and
`SET`, 0.063 ms for `INCR`.

### In the host process (the store alone)

| Operation | Postgres p50 / p99 | SQLite p50 / p99 |
|---|---|---|
| `get`, from the cache | 0.000 / 0.001 | 0.000 / 0.000 |
| `get`, from the table | 0.07 / 0.13 | 0.04 / 0.06 |
| `set` | 0.25 to 0.28 / 0.70 to 0.82 | 0.04 / 0.07 |
| `incr` | 0.28 to 0.32 / 0.76 to 0.87 | 0.05 / 0.08 |

### Many writers at once on Postgres (BLOK-302), 2026-12-24

`SqlKv` `set` in the host process, 5 seconds a cell, on a 4-vCPU cloud container with Postgres 16. "5 ms commit" sets
`commit_delay` to 5 ms, as a disk whose flush takes that long.

| Clients | Note inside the write (before) | Note after the commit |
|---|---|---|
| 1 | 1,028/s | 1,410/s |
| 32 | 3,898/s | 9,506/s |
| 1, 5 ms commit | 142/s | 146/s |
| 32, 5 ms commit | 172/s | 4,749/s |

A `NOTIFY` inside the write held a lock of the whole server until its commit was on disk, so writes went one at a time. The
price of telling later: if a replica dies between the two, the others may serve the value before it for 5 seconds at most, since on
Postgres a cached value is read from the table again after that long.

## Reading

- **`get` passes the bar on both databases**, from the cache (p99 under 0.2 ms) and from the table
  (under 1 ms on Postgres, 0.2 ms on SQLite). Most of a cached `get` is the worker round trip
  (about 0.07 ms at p50).
- **`set` on SQLite passes** (p99 0.31 ms). **`set` on Postgres misses by about 0.3 ms** (p99 1.2
  to 1.3 ms): it waits for its commit's WAL flush, and Redis, measured here as a cache with no
  persistence, waits for nothing. The store alone answers `set` at p99 0.7 to 0.8 ms; the node adds
  the round trip and the scheduling of three processes on 4 vCPUs.
- **With `synchronous_commit = off`** (one run, not the default): `set` from a node p50 0.25 ms,
  p99 0.51 ms; `incr` p99 0.55 ms. That is ADR 0050's open question 3 (a "volatile" namespace that
  may lose the last writes on a Postgres crash); this change keeps every write durable, so it is not
  turned on.
- Redis is 2 to 15 times faster at every percentile here. The KV keeps what Redis as a cache does
  not: every acknowledged write survives a restart of the app and of Postgres, and counters are
  exact across replicas.
- Not measured: Postgres on another machine (`aca`), Redis with AOF
  `everysec` or `always`, and the other eleven languages (they do not have `ctx.kv` yet).
