# blok-tsdb

BLOK's embedded time-series store: the storage engine behind BLOK's own metrics
(CLOUD-10; BLOK Cloud ADR 0047, "Metrics — where the series live and how they are
queried"). The PromQL subset lives in `blok-promql`; `blokctl serve` wires both. This
crate is synchronous, owns no thread and has no async runtime.

```rust
use blok_tsdb::{Labels, Matcher, Tsdb, TsdbOptions};

let mut db = Tsdb::open("/var/lib/blok/tsdb", TsdbOptions::default())?;
let target: Labels = [("team", "t1"), ("app", "shop"), ("job", "blok"), ("instance", "r1")]
    .into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
db.ingest_scrape(&metrics_body, &target, now_ms)?;      // a /metrics scrape
let series = db.team("t1").select(&[Matcher::eq("__name__", "blok_workflow_runs_total")], from, to)?;
db.flush()?;            // from a timer, if appends can pause longer than flush_interval
db.maintain(now_ms)?;   // every few minutes: cut, retention, downsampling, compaction
```

## Guarantees

| What | How |
|---|---|
| A crash loses at most `flush_interval` (10 s) of appends | Appends go to the head and a WAL buffer; every `flush_interval` (checked on append, or `flush()`) and on `close`/drop the WAL is written and `fsync`ed. Replay stops at the first torn or corrupt frame and truncates there. |
| Never half a block | A block is written into `blocks/.tmp-<name>`, each file `fsync`ed, renamed, and the directory `fsync`ed. `.tmp-*` directories are removed at open. |
| Compaction and downsampling never lose or double data | The new block names its `sources` and is on disk before they are deleted; at open, a block named as a source by another is deleted. |
| Blocks are checked | The index carries a crc32 of itself and of every chunk; a mismatch is `tsdb_corrupt`. |
| Tenancy | Every series carries non-empty `team` and `app` (`missing_tenant_label`). Scraped labels never override target labels (kept as `exported_<name>`). `Tsdb::team(t)` adds `team="t"` to every read. |
| Series cap | A new head series past its team's cap (`max_series_per_team`, per-team overrides) fails with `series_limit`; existing series and other teams keep ingesting. |

## On disk

```
<dir>/wal                  framed records: len u32, crc32 u32, payload (series | sample batch)
<dir>/blocks/b0000000001/  meta.json, index, chunks
```

- **Chunks** (≤ 120 samples): Gorilla encoding as Prometheus' XOR chunk: a 2-byte count, the first
  timestamp as a zigzag varint and value as 64 bits, then delta-of-delta timestamps in
  `0 / 10+14 / 110+17 / 1110+20 / 1111+64` bit buckets and XOR-ed values with a reused
  leading/trailing-zero window. Bit patterns round-trip exactly (staleness `NaN` included).
- **Index**: a symbol table (each label name/value once), series sorted by labels with symbol ids
  and chunk references (time span, offset, length, crc32).
- **meta.json**: `[mint, maxt)`, `resolution_ms` (0 = raw), counts, `level`, `sources`.

## Lifecycle

- **Cut**: when the head spans 1.5 block ranges past an aligned block start, that 2 h range
  becomes a block and the WAL is rewritten (temp file + rename) with what the head keeps. Samples
  older than the newest block's end are refused (`out_of_bounds`), as are out-of-order ones.
- **Compaction**: blocks of one resolution inside a closed window of each `compaction_ranges_ms`
  (6 h, then 24 h) merge into one.
- **Downsampling**: raw blocks whose range ended more than `downsample_after_ms` (15 d) ago are
  replaced by a 5-minute copy keeping, per series and per 5-minute bucket, the **last sample with
  its original timestamp and value** (staleness markers included). Counters and histogram
  `_bucket`/`_sum`/`_count` stay exact at those points, so `rate`/`increase` over ≥ 2 buckets hold;
  gauges keep their last value per bucket (no min/max/mean).
- **Retention**: blocks whose range ended more than `retention_ms` (90 d) ago are deleted whole.
- **Staleness**: a series a target exported in its previous scrape and not in this one gets the
  Prometheus staleness marker (`STALE_NAN_BITS`).

## Numbers

`cargo test -p blok-tsdb --release --test bench -- --ignored --nocapture` (2 000 series × 6 h
at 15 s, one 4-core shared machine, Dec 2026):

| Workload | Ingest | Bytes/sample on disk after compaction |
|---|---|---|
| steady (exact 15 s, small counter steps, gauges change every 20th scrape) | ≈ 1.4 M samples/s | 1.29 |
| jittery (ms jitter, random gauge every scrape) | ≈ 1.3 M samples/s | 3.56 |

The comparison with Prometheus on the same data (ADR 0047's 2× bar) is not run yet.
