# Connection store read latency (CLOUD-21)

What a step pays to get `ctx.connections.<name>` from the `db` and `cloud` connection stores
([connection-stores.md](../architecture/connection-stores.md)). No bar (ADR 0055): published so a
regression shows.

Run:

```bash
cargo test -p blok-cli --lib connection_store::tests::read_latency -- --ignored --nocapture
```

2026-12-21, 4-core cloud VM shared with two other builds, **debug build** (unoptimized; a release
build is faster, the ratios hold), SQLite file database:

| Path | n | p50 | p99 |
|---|---:|---:|---:|
| Cache hit (`db` or `cloud`, within `cacheSeconds`) | 20 000 | 1.7 µs | 2.3 µs |
| `db` store resolution: select + check audit + open AES-GCM + append a read-log row | 2 000 | 792 µs | 1.7 ms |
| `cloud` store fetch from a loopback mock control plane (HTTP/1.1, keep-alive) | 2 000 | 435 µs | 869 µs |

Reading it:

- With the default `cacheSeconds` of 60, a replica pays a store resolution once per connection per
  minute; every other step pays the cache hit.
- Most of a `db` resolution is the read-log append (it reads the chain's head, then inserts with
  the unique `prev_hash`), one SQLite transaction. On Postgres it adds two round trips to the
  database.
- A real `cloud` fetch adds the network round trip to the control plane and its unsealing and
  read-log write there; the mock answers from memory.
