# Streams on the host database (CLOUD-8)

Status: preview. The ADR of the log as a whole (CLOUD-7) is separate; this page records how the
Postgres/SQLite tier (CLOUD-8) and the optional file-segment tier (CLOUD-9) are built.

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

`stream/append@1` runs one list of statements through `ctx.sql`: it moves the partition's head
past the offset it takes (locking the row) and inserts the record there. Two appends to one
partition therefore commit in offset order, and a reader never sees offset 6 before offset 5
commits. Inside a `transaction` block the append commits or rolls back with the block (and holds
the partition's head until then). The unique index on `(stream, record_id)` leaves out an id
already in the stream (`ON CONFLICT DO NOTHING`); the offset taken for it stays unused, so
offsets may have gaps, as after retention or compaction.

`stream/append-batch@1` does the same for up to 10,000 records in one transaction: it takes the
offsets of up to 500 records at a time and inserts them with one statement, partition by partition
in number order, so two batches never wait on each other in a circle for heads. One commit (one fsync)
covers the batch, and either all of it is appended or none.

No append looks an id up with a query first: on a stream newer than the table's statistics
Postgres expects one row for `stream = ..`, answers from any index that starts with the stream,
and reads the whole stream per record until the next `ANALYZE`.

## Consuming

`serve --workers` runs one task per partition of each `stream` trigger. A task claims the
group's offset row with a lease (20 s, renewed while it works), reads up to 64 records from
`next_offset` and runs each as the durable run `stream:<stream>:<group>:<partition>:<offset>`;
after the run succeeds it moves `next_offset` past the record, fenced by `owner`. A failed run
leaves the offset where it is, counts the attempt and its error, and the record runs again after
a backoff (`min(2^(n-1) × 500 ms, 5 min)`, jittered) before any later record. A record that keeps
failing holds its partition until it succeeds or `blokctl stream reset --to-offset` skips it,
unless the trigger sets `maxAttempts` (BLOK-251): after that many failures, or at once for an error
that is not retryable, the record is appended to the stream `<name>.dead` (its id is its run's, so
a crash in between writes it once) with its value, error and attempts, and the offset moves on.

A record that kills the process (out of memory) records no failure, so a worker counts the first
record it runs on a partition it just took before running it (BLOK-252): after a crash, that is the
record the crash cut short. Deploys and crashes elsewhere cut records short too, so these get 5
attempts more than `maxAttempts`. After them the run undoes what it did and the record goes to
`<name>.dead` with `run_never_ended`.

After `kill -9`, the killed process's lease runs out and another task (or the restarted one)
claims the partition: every record before the one in flight was committed, none after it was
started, and the one in flight runs again as the same run, so the steps it finished replay from
the journal. Nothing is lost; at most that record is delivered twice.

## A source: messages from a broker (ADR 0061)

A trigger's `source` names a node with the effect `stream.source` that listens to a broker (`rabbitmq/listen@1`,
`kafka/listen@1`, `mqtt/listen@1` in the catalog). One replica holds it by a 20 s lease on its row in
`blok_stream_sources` (host migration 21: stream, node, cursor, `owner` + `lease_until_ms`, `attempts`,
`last_error_json`). `ctx.deliver(messages, cursor)` appends the messages and moves the cursor in one transaction,
fenced by the owner, and the node acknowledges the broker after it returns. An id already in the stream is left out. The
source waits while a group has 10,000 records to run, and with no `retention` or `compact` the records every group
finished over 7 days ago are deleted. `blokctl stream ls` shows who holds the source and its last error.

## Retention and compaction

Each trigger may set `retention: { maxAge, maxBytes }` and `compact`. Triggers on one stream keep
the most any of them asks for. Every minute the workers delete records older than `maxAge`, the
oldest records of a partition while its values exceed `maxBytes` (the newest stays), and, with
`compact`, every keyed record a newer record of its key replaces. A group whose next record was
deleted goes on with the next one kept.

## File-segment tier (CLOUD-9)

Optional, for streams that keep more than a database should hold. `serve --workers` turns it on
with `BLOK_STREAM_SEGMENTS_DIR`:

| Variable | Default | Meaning |
|---|---|---|
| `BLOK_STREAM_SEGMENTS_DIR` | unset (off) | The directory of segment files |
| `BLOK_STREAM_TIER_KEEP_RECORDS` | 10000 | Records per partition kept in the database; older ones move |
| `BLOK_STREAM_TIER_KEEP_AGE` | unset | Records older than this (`1h`) move too |
| `BLOK_STREAM_SEGMENT_BYTES` | 64 MiB | The size a segment file grows to before the next one opens |
| `BLOK_STREAM_FSYNC` | `always` | `always` (an fsync per batch moved), `never`, or an interval (`200ms`) |

- **Layout.** `<dir>/<stream>/<partition>/<base offset>.log` and `.index`; the stream's name has
  every byte but `[A-Za-z0-9_-]` written as `%XX`. A record's frame is its length, a CRC-32 of its
  bytes, then offset, append time, id, key and JSON value. The sparse index holds an
  `(offset, position)` pair every 4 KiB; it is derived from the log and rebuilt when it disagrees.
- **Moving.** Every 5 s a task moves, per partition, the oldest records past the count or the age
  from the database into the newest segment (in batches of 1,000), and only then deletes them from
  the database. Only a prefix moves, so the two tiers always split a partition at one offset: the
  segments hold what is below the newest segment's next offset, the database the rest. A crash
  between the append and the delete leaves copies in the database below that offset: every read
  skips them and the next move deletes them.
- **Reading.** A consumer reads by offset from the segments, then from the database; if a move
  ran between the two reads it reads again, so no record is skipped. `blokctl stream ls` shows each
  partition's segments and `stream reset --to-time` finds the offset in them too (both read the
  directory without locking it; they need the same `BLOK_STREAM_SEGMENTS_DIR`).
- **Crash recovery.** Opening a partition checks each segment from its last index entry that
  still reads back, and cuts the log after the last record whose CRC holds (a torn or corrupt
  record and everything after it in that file). A record cut that way is still in the database,
  since the move deletes only after the append returned, and moves again.
- **Retention** deletes whole segments: each whose newest record is past `maxAge`, then the oldest
  while segments and database together pass `maxBytes`. Compaction applies to the database part
  only.
- **Limits.** One process writes a segment directory (an exclusive lock on `<dir>/.lock`; a
  second `serve --workers` on it consumes no stream rather than skip records), so the tier fits a
  single-replica worker or one worker per volume. An id appended again after its record moved out
  of the database is appended again (as after retention). Turning the tier off after records moved
  hides those records from consumers; keep the directory configured. The numbers are in
  [`docs/benchmarks/streams.md`](../benchmarks/streams.md).

## Operating

- `blokctl stream ls [--json]`: per stream its partitions, records and bytes; per group and
  partition the offset, head, lag, holder and the failing record's error.
- `blokctl stream tail <stream> [--partition N] [--limit N]`.
- `blokctl stream reset <stream> <group> --earliest | --latest | --to-offset N | --to-time T
  [--partition N]` moves the group and drops its holder; the workers read the new offset at their
  next poll (a record in flight may still finish). It says how many records run again and how many
  it skips, and refuses an offset past the end. Moved back, each record runs as a new run
  (`stream:<stream>:<group>:<partition>:<offset>:replay-<n>`), so its effects happen again
  (BLOK-496); a retry of one is still the same run.

## Not yet

Counting the attempts of a record that kills the process (BLOK-252), tombstones (a keyed record with a null value removing the key), and
the TypeScript/Rust workflow helpers for the trigger.
