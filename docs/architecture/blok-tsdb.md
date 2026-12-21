# blok-tsdb: BLOK's embedded metric store

- Status: implemented (CLOUD-10) and used by `blokctl serve` and `dev` for apps with
  `blokctl obs add metrics --backend blok` (CLOUD-200, [guide](../guides/own-observability.md))
- Design: BLOK Cloud ADR 0047 "Metrics — where the series live and how they are queried"
  (private repository), piece 4 of ADR 0021
- Crate: [`crates/blok-tsdb`](../../crates/blok-tsdb/README.md)

## What it is

A Prometheus-style TSDB in one synchronous crate, so BLOK's metrics no longer need a
Prometheus beside the app (ADR 0031 "points outside" stays possible):

- ingest of the Prometheus text exposition (`/metrics` of `blokctl serve`), with target labels
  (`team`, `app`, `job`, `instance`) that a scraped app cannot override;
- an in-memory head plus a write-ahead log `fsync`ed every 10 s (configurable): a `kill -9`
  loses at most that interval;
- immutable 2 h blocks of Gorilla-compressed chunks, written to a temporary directory and
  renamed, compacted into 6 h and 24 h blocks, downsampled to 5 minutes after 15 days (last
  sample per bucket) and deleted after 90 days;
- tenancy by label set (`team`, `app` on every series), a per-team series cap
  (`series_limit`) and a team-scoped read view;
- reads by label matchers (`=`, `!=`, `=~`, `!~`, anchored) over a time range, label names and
  values: the API the PromQL subset (`blok-promql`) evaluates on.

Metadata (alert rules, silences, dashboards, per-team retention) stays in Postgres as the ADR
decides; it is not in this crate.

## Guarantees and their tests

| Guarantee | Test (`crates/blok-tsdb/tests/`) |
|---|---|
| Chunks round-trip bit for bit (NaN, staleness marker, ±Inf, extreme timestamps) | `chunk_roundtrip.rs` (2 000 random seeds) |
| A crash loses only what came after the last WAL flush; a torn WAL tail is dropped | `storage.rs`: `a_crash_loses_only_...`, `a_torn_wal_tail_...`, `a_crash_after_a_block_cut_...` |
| Never half a block; an interrupted compaction keeps data once | `a_crash_after_a_compaction_wrote_its_block_keeps_the_data_once` |
| Cut, reopen, compaction, retention, downsampling | `the_head_is_cut_...`, `compaction_...`, `retention_...`, `downsampling_...` |
| Tenancy, series cap, staleness, matcher semantics | `every_series_needs_team_and_app`, `the_series_cap_...`, `scrape_ingest_adds_target_labels_...`, `team_views_...`, `matchers_follow_prometheus_semantics` |
| Exposition parser on a BLOK `/metrics` body | `exposition.rs` |

## Open against the ADR 0047 bar

- Benchmark against Prometheus on the same machine (bytes/sample and query p99 within 2×) is
  not run; the crate's own bench prints ingest rate and bytes/sample.
- Remote write (`POST /api/v1/write`), the HTTP query API, per-team retention, backup/restore,
  Studio state and the runbook belong to the integration work.
- The head selects by scanning its series (no postings index yet); blocks keep their index in
  memory and read chunks on demand.
