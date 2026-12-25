# blok-logs

BLOK's log store: ingest, an index per day and team, and search by label, time and text.
Plane **CLOUD-14**; design in BLOK Cloud's ADR 0048 (*Logs and outside traces*, §`blok-logs`
points 1, 2, 3, 5 and 6, and §The bar). This crate is the storage and search library; the HTTP
search and count routes (`GET /__blok/api/logs/search`, `/logs/count`) and what feeds it are in `blokctl serve` (`blokctl obs
add logging --backend blok`, [guide](../../docs/guides/own-observability.md)). Outside OTLP **traces** (point 4, CLOUD-15) are not here.

## Ingest

| Format | `Format` | Shape |
|---|---|---|
| NDJSON | `Ndjson` | one JSON object per line: what `blokctl serve` writes on stderr (`tsMs`, `level`, `service`, `msg`, `trace_id`, `run_id`, ...) and what the BLOK Cloud `http` log drain sends (`timestamp`, `level`, `message`, `source`, `replica`, `project`, `environment`). A line that is not a JSON object is kept whole as the message. |
| OTLP/HTTP JSON | `OtlpJson` | `ExportLogsServiceRequest`: `resourceLogs[].scopeLogs[].logRecords[]` |
| OTLP/HTTP protobuf | `OtlpProtobuf` | the same message in protobuf (`application/x-protobuf`), decoded by prost from the logs messages derived in `otlp_pb.rs` |

Each line becomes a `LogLine`:

| Field | NDJSON keys (first found) | OTLP |
|---|---|---|
| `time_ns` | `tsMs` (ms), `timestamp`, `time`, `ts`, `@timestamp` (RFC 3339, or epoch s/ms/µs/ns by size); else ingest time | `timeUnixNano`, else `observedTimeUnixNano` |
| `level` | `level`, `severity`, `lvl`, `levelname`, lowercased (`warning` → `warn`, `err` → `error`, ...) | `severityText`, else `severityNumber` (9-12 info, 13-16 warn, 17-20 error, ...) |
| `message` | `message`, `msg`, `body` | `body` (a non-string body as JSON) |
| `app` | `app`, `service`, `project` | resource `service.name` |
| `environment` | `environment`, `env` | `deployment.environment(.name)` |
| `replica` | `replica`, `instance`, `host`, `hostname` | `service.instance.id`, `host.name` |
| `source` | `source`, `stream` | |
| `trace_id`, `span_id` | `trace_id`/`traceId`, `span_id`/`spanId` (lowercased) | `traceId`, `spanId` (hex) |
| `run_id` | `run_id`, `runId` | attribute `blok.run_id` / `run_id` |
| `labels` | every other scalar key | every other resource and record attribute |
| `raw` | the line as it arrived | the log record as JSON (empty for protobuf) |

A line keeps at most 64 labels, each key and value cut to 256 bytes.

## On disk

```
<root>/<team>/
  raw/<first seq, 20 digits>.ndjson   raw log segments: {"seq","at","line"} per line
  cursor.json                         where the indexer has committed up to (segment, offset, next seq)
  days/<YYYY-MM-DD>/                  one tantivy index per UTC day of ingest
```

A team name is 1 to 64 of `A-Z a-z 0-9 _ - .`, not starting with a dot; anything else is refused
(`Error::InvalidTeam`), so a name never leaves the root.

Index fields: `time` (i64 ns, indexed + fast, the sort key), `seq` (u64, indexed + fast),
`level`, `app`, `environment`, `replica`, `source`, `trace_id`, `span_id`, `run_id` (raw
keywords), `label` (one `key=value` keyword per label), `message` (full text, default tokenizer:
lowercased words with positions), and `doc` (stored: the whole `LogLine` as JSON with its `seq`).
Each commit's payload holds `DayMeta { max_seq, min_ns, max_ns, lines }`.

A line goes to the index of the UTC day it was **ingested** (not the day it claims), so a late or
clock-skewed line never reopens a closed day; `min_ns`/`max_ns` let a search skip the days a time
range does not touch. Every day but today is closed: its writer is dropped once its raw lines are
indexed, and it is read-only from then on.

## Guarantees

- **Acknowledged means durable.** `ingest` serializes the batch, appends it to the active segment
  in one write and `fsync`s it before returning `Ok`; a failed write is cut back off the segment.
  Each line gets the team's next ingest sequence number (`IngestReceipt { first_seq, lines }`).
- **Never lost, never twice.** `index_pending` reads whole lines from the committed cursor up to
  the synced end of the raw log, adds them to their day's index, commits each index with its
  `max_seq` in the payload, then writes the cursor (temp file, `fsync`, rename, `fsync` of the
  directory) and deletes the segments it moved past. A crash anywhere in between re-reads from the
  old cursor, and each day index skips the sequence numbers it already committed
  (`IndexReport.duplicates`). On open, a torn last line (a write that never returned) is cut off
  the active segment. Tests: `a_crash_loses_no_acknowledged_line_and_duplicates_none`.
- **Searchable after indexing.** A line is searchable once `index_pending` has run after its
  ingest; `spawn_indexer(store, every, stop)` runs it on a thread (and the limits once a minute).
- **Teams are apart.** Each team has its own directory and indexes; `search(team, query)` takes
  the team from its caller (the server's authenticated team) and nothing in the query names one.

## Search

`LogStore::search(team, &Query)` returns up to `limit` (default 100, at most 10 000) `Hit { seq,
line }`, newest first (by `time_ns`, then `seq`). Every set part of the `Query` must match:

- `levels` (any of), `app`, `environment`, `replica`, `source`, `trace_id`, `run_id`: exact values;
- `labels`: `(key, value)` pairs that must all be set;
- `start_ns` (inclusive) and `end_ns` (exclusive);
- `text`, a subset of tantivy's query syntax:
  - bare terms search the message, and **all** must match: `payment failed`;
  - `"card declined"`: a phrase, words in that order;
  - `AND`, `OR`, `NOT` / `-term` / `+term`, and parentheses: `(ana OR bob) AND NOT invoice`;
    use parentheses when mixing `AND` and `OR`; a query of only negations needs a term or a filter;
  - `field:value` for `level`, `app`, `environment`, `replica`, `source`, `trace_id`, `span_id`,
    `run_id`, `label`, `message`: `level:error AND app:billing`, `label:"user=ana"`. Any other
    field name (`team:`, `time:`, `doc:`) is refused with `Error::InvalidQuery`.

## Count and sum

`LogStore::count(team, &Count)` counts the lines a `Query` matches, or adds up a number in them
(`sum: "durationMs"`), per value of a field or label (`by`) and per step of time (`step_ns`). It
answers with the values that have the most lines (20, at most 100) and how much was left out.

It reads no stored line: the values come from the term dictionary and postings, the time from the
`time` column, one segment per core, so it works on day indexes written by any earlier version.
Refused with `Error::InvalidQuery`: more than 2,000 steps, and more than 200,000 different values
of `by` among the matching lines.

`cargo test --release -p blok-logs --test bench count_by -- --ignored --nocapture` measures it over
one day of 5 million lines (2026-12-24, a 4-core Linux VM, p50 of 20):

| Count, 24 hourly steps | 4 cores | 1 core |
|---|---|---|
| by level | 30 ms | 43 ms |
| lines of level `error` | 8 ms | 20 ms |
| `error` by app | 14 ms | 35 ms |
| lines with a word, by level | 8 ms | 29 ms |
| by a label with 1,000 values | 54 ms | 157 ms |
| sum of a number, by app | 58 ms | 150 ms |

## Limits

`Limits { retention_days, disk_cap_bytes }` per team (`set_limits`; default 7 days and 5 GB, the
ADR's proposal for the free tier). `enforce_limits(team)`:

1. deletes every closed day older than `today - retention_days` (`LimitKind::Retention`);
2. while the team's directory is over `disk_cap_bytes`, deletes the oldest closed day
   (`LimitKind::DiskCap`); when only today's index is left and it is still over, records
   `LimitKind::OverCap` and `ingest` refuses with `Error::OverDiskCap` until a later
   `enforce_limits` finds it under (a higher cap, or the next day).

Each event is returned, logged with `tracing::warn!`, and ingested into the team's own logs as an
`app:blok-logs` line with labels `event`, `day` and `bytes`, so it shows in Studio next to the
lines it is about.

## Benchmark

`cargo test --release -p blok-logs --test bench -- --ignored --nocapture` ingests 200 000 BLOK
NDJSON lines in batches of 1 000 (one `fsync` each, indexing every 20 batches) and runs 500 queries
(terms, a phrase, a negation, field filters, a trace id, a label, a run id, a time range).
`BLOK_LOGS_BENCH_LINES` changes the line count.

First run (2026-12-21, a shared 4-core Linux VM under a load average of ~7, release build):
35 MiB of NDJSON; ingest alone (parse, append, `fsync`) 225 000 lines/s; ingest plus indexing
until every line is searchable 48 000 lines/s (one indexing thread); 61 MiB on disk; 500
queries with limit 100: p50 0.75 ms, p99 3.3 ms. The ADR's bar compares these with Loki on the same
machine; that comparison is not part of this crate yet.

## Not yet

- The comparison with Loki (same queries in LogQL, same line sets; ingest ≥ 50% of Loki's, query
  p99 ≤ 2× Loki's) and the numbers in `docs/benchmarks/`.
- HTTP ingest routes for other services' logs (`POST /v1/logs`, `POST /ingest/ndjson`).
- Outside OTLP traces (CLOUD-15).
- Persisted per-team limits (the caller sets them at start), backup and restore of closed days,
  merging small teams' days.
