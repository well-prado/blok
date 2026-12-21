# Streams on the host database (CLOUD-8)

Status: preview. The ADR of the log as a whole (file segments, CLOUD-7 and CLOUD-9) is separate;
this page records how the Postgres/SQLite tier is built.

## Model

- A **stream** has `partitions` (1 to 256; it only ever gains some). Each partition is an
  append-only list of records with offsets 0, 1, 2, ...
- A **record** has an id (unique in the stream), an optional key, a JSON value (up to 1 MiB) and
  the time it was appended. A key always goes to the same partition (FNV-1a of the key modulo the
  partitions), so records of one key keep their order.
- A **consumer group** has, per partition, `next_offset`: the first record it has not finished.

## Tables (host migration 14)

| Table | Holds |
|---|---|
| `blok_streams` | name, partitions |
| `blok_stream_heads` | per partition, the offset the next append gets |
| `blok_stream_records` | the records; unique `(stream, record_id)` |
| `blok_stream_offsets` | per group and partition: `next_offset`, `owner` + `lease_until_ms`, `attempts`, `last_error_json` |

## Appending

`stream/append@1` runs one list of statements through `ctx.sql`: it bumps the partition's head
(locking the row) and inserts the record at the head's old value, both skipped when the id is
already in the stream. Two appends to one partition therefore commit in offset order, and a
reader never sees offset 6 before offset 5 commits. Inside a `transaction` block the append
commits or rolls back with the block (and holds the partition's head until then).

## Consuming

`serve --workers` runs one task per partition of each `stream` trigger. A task claims the
group's offset row with a lease (20 s, renewed while it works), reads up to 64 records from
`next_offset` and runs each as the durable run `stream:<stream>:<group>:<partition>:<offset>`;
after the run succeeds it moves `next_offset` past the record, fenced by `owner`. A failed run
leaves the offset where it is, counts the attempt and its error, and the record runs again after
a backoff (`min(2^(n-1) × 500 ms, 10 s)`, jittered) before any later record. A record that keeps
failing holds its partition until it succeeds or `blokctl stream reset --to-offset` skips it.

After `kill -9`, the killed process's lease runs out and another task (or the restarted one)
claims the partition: every record before the one in flight was committed, none after it was
started, and the one in flight runs again as the same run, so the steps it finished replay from
the journal. Nothing is lost; at most that record is delivered twice.

## Retention and compaction

Each trigger may set `retention: { maxAge, maxBytes }` and `compact`. Triggers on one stream keep
the most any of them asks for. Every minute the workers delete records older than `maxAge`, the
oldest records of a partition while its values exceed `maxBytes` (the newest stays), and, with
`compact`, every keyed record a newer record of its key replaces. A group whose next record was
deleted goes on with the next one kept.

## Operating

- `blokctl stream ls [--json]`: per stream its partitions, records and bytes; per group and
  partition the offset, head, lag, holder and the failing record's error.
- `blokctl stream tail <stream> [--partition N] [--limit N]`.
- `blokctl stream reset <stream> <group> --earliest | --latest | --to-offset N | --to-time T
  [--partition N]` moves the group and drops its holder; the workers read the new offset at their
  next poll (a record in flight may still finish).

## Not yet

File-segment tier (CLOUD-9), published throughput numbers, Studio panel, a dead-letter for
records that keep failing, tombstones (a keyed record with a null value removing the key), and
the TypeScript/Rust workflow helpers for the trigger.
