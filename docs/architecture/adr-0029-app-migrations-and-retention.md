# ADR 0029: App migrations and retention in `blokctl serve`

- Status: Proposed
- Date: 2026-12-13
- Scope: `blok-store-sql` (`app_migrations.rs`, `retention.rs`, `schema.rs`), `blok-cli` (`migrate`,
  `serve`, `dev`)

## Context

Two things a production app needs from `blokctl serve`, and that the payment gateway
(`~/Projects/blok-pagamentos`, README §6 item 4) asks for:

- **Versioned app migrations.** The host's own tables already migrate (ADR 0022, scope `host`). An app's
  tables did not: handlers ran `CREATE TABLE IF NOT EXISTS` through `ctx.sql`, so no column, constraint or
  index could be changed safely. A ledger needs its constraints managed by migrations.
- **Retention.** ADR 0022 left it open: nothing was ever deleted. Every run, step, event, undo row, trace
  span, plan and idempotency row stayed forever.

## Decision

### App migrations

- **Files.** A project's migrations are `migrations/NNNN_name.sql`, applied in name order. The name is
  fixed: a number, `_`, a name, `.sql`. Name order must equal number order, and no two files share a
  number; `blokctl` refuses the project otherwise (`migration_order`, `migration_name`).
- **Record.** Each applied file is a row of `blok_schema_migrations` with scope `app`, its number as
  `version`, its file name and a `checksum` (`sha256:` of the file, CRLF read as LF so a Windows checkout
  matches a Linux one). Host migration 6 adds the `checksum` column.
- **One transaction per file.** A file runs, and is recorded, in one transaction:
  - Postgres takes the schema lock (`pg_advisory_xact_lock`, the one host migrations take), then sets
    `lock_timeout = 10s`, so an `ALTER TABLE` queued behind a long query fails the boot instead of
    blocking every query on that table while it waits.
  - SQLite opens it with `BEGIN IMMEDIATE`.
  - Under the lock it checks again whether the version is recorded: replicas booting together apply each
    file once, and the others skip it.
  - A file holds several statements: Postgres runs them as one simple query.
  - A failing file is rolled back whole and stops the files after it (`migration_failed`, naming the
    file). DDL is transactional on both databases, so nothing of it stays.
- **Changed files stop everything.** Before applying anything, an applied file whose checksum changed
  fails with `migration_changed`, naming the file and both checksums. Nothing is applied.
- **A recorded version with no file** is left alone, as host migrations are: during a rolling upgrade an
  older replica boots after a newer one migrated.
- **A file that holds only comments** (what `migrate new` writes) is refused (`migration_empty`): applying
  it would record it empty, and its statements, once written, would then be a changed file.
- **When.** `serve` and `dev` apply pending migrations at boot, after the host schema and before they
  serve. Any failure stops the boot. `--memory` applies them to its in-memory SQLite, so `ctx.sql`
  finds the same tables.
- **Dev hot reload.** `dev` watches `migrations/` (every 250 ms, applied once two scans agree, as the
  handler reloader waits) and applies a new file while it serves. A failure is printed and the server
  keeps serving.
- **Commands.**
  - `blokctl migrate status [--db]` lists each file as applied, pending or changed, and each recorded
    version that has no file.
  - `blokctl migrate up [--db]` applies the pending ones.
  - `blokctl migrate new <name>` writes `migrations/NNNN_<name>.sql` with the next number (4 digits, or
    the width already in use), never overwriting.
  - The database is picked as `serve` picks it: `--db`, else `DATABASE_URL`, else `.blok/dev.sqlite`.

Not supported: statements that cannot run in a transaction (`CREATE INDEX CONCURRENTLY`, `VACUUM`), and a
file's own `BEGIN`/`COMMIT`. A migration is forward only; there are no down files.

### Retention

- **What is deleted**, by `serve --workers`:
  - finished runs whose last write (`updated_at_ms`, the end for a finished run) is older than the age,
    with every row keyed by their id: steps, events, undo rows, signals, trace spans and the trace run;
  - traces of runs with no journal row (`"durable": false`) started before the age;
  - stored plans no run references, created before the age, once a newer plan of the same workflow
    exists;
  - idempotency rows past their expiry.
- **Finished** means `completed`, `failed`, `compensated` or `abandoned`: a list of what is finished, not
  of what is not. `running`, `waiting`, `queued`, `unwinding`, `stuck` and any status added later are
  never deleted, however old.
- **The newest plan of each workflow stays.** An engine stores a plan once and keeps it in memory
  (`Engine::store_plan`), so a monthly cron whose plan no run referenced for 30 days would start a run on a
  deleted plan. Only a plan a newer one replaced can go.
- **Small batches.** A batch is at most 500 rows of each kind, each kind in its own transaction:
  - Runs: one `DELETE ... WHERE run_id IN (SELECT ... LIMIT 500) RETURNING run_id`, then the rows of
    those ids in each table keyed by run, in the same transaction. Deleting the run first means a
    concurrent resume finds no row, instead of a run whose steps are gone. Postgres picks the rows with
    `FOR UPDATE SKIP LOCKED`, so a row another transaction holds waits for the next pass.
  - A pass repeats batches until every kind comes back short.
- **One replica at a time.** A pass runs under a `blok_leases` lease (`blok.retention`/`pass`, limit 1,
  60 s), renewed before every batch and released at the end. A replica that does not get it skips the
  pass. A replica killed mid-pass leaves the lease to expire, and its batch in flight rolls back.
- **When.** The first pass 5 s after boot, then every 10 minutes. A pass that deleted something logs one
  line with the counts and the time.
- **Indexes** (host migration 6):
  - `blok_runs_finished`: `blok_runs (updated_at_ms) WHERE status IN (<finished>)`. Partial, so running
    runs are not in it. Only the release of a failed attempt (`journal.rs`, which sets `updated_at_ms`
    and nothing else indexed) loses Postgres's HOT update; every other write either leaves
    `updated_at_ms` alone (lease renewal) or already changes an indexed column (status, `next_at_ms`).
  - `blok_runs_plan` on `plan_hash` and `blok_workflow_plans_age` on `(workflow_id, created_at_ms)`, so
    the plan sweep probes instead of scanning runs.
  - Traces and idempotency rows use the indexes they had. SQLite has no statistics, so the run batch names
    its index (`INDEXED BY`); a test checks every batch's plan on SQLite.

### Settings

- `blok.json`: `"retention": { "age": "30d" }`. An age is `<n>d` or `<n>h`, at least `1h`; `"off"` keeps
  everything.
- `BLOK_RETENTION_AGE` overrides `blok.json`, so operators change it without a new image.
- `"traces": "3d"` next to `"age"` (`BLOK_TRACE_RETENTION_AGE`) deletes the traces of ended runs earlier
  than the runs (BLOK-242). In the 24-hour load test traces were half of the database, and an app may need
  a run's journal for a month but its spans for a few days. `off` or longer than `age`, a trace goes
  with its run; absent, so does a trace of a durable or failed run, while one of a run that kept no journal
  and succeeded goes after 7 days (BLOK-384); with `"age": "off"`, runs stay and only traces go. An open run always keeps its trace.
- A bad value stops `serve` at boot (`invalid_retention`).
- **Default: 30 days.** A month covers a monthly billing cycle compared with the one before it, and the
  support questions about recent runs. Money and audit records belong in the app's own tables (the
  gateway's ledger), which retention never reads. The journal of a busy app stays bounded at one month of
  runs. An app that must keep run history longer sets the age, or `off`.

## Measurements

Postgres 17.12 on the development machine (Apple M4), one retention pass over 1,031,011 rows, 1,001,000
of them to delete (45,000 finished durable runs with steps, events, trace run and spans; 40,000 trace-only
runs; 85,000 expired idempotency rows; 1,000 replaced plans) and 30,011 that must stay (2,000 old running
runs with all their rows, the newest plans), while a writer starts runs (a run row and a step, one
transaction each). `crates/blok-store-sql/tests/retention_bench.rs`, two runs:

| | run 1 | run 2 |
|---|---|---|
| pass (171 steps of up to 500 rows per kind) | 17.6 s | 14.2 s |
| rows deleted per second | 55,825 | 70,278 |
| longest step | 709 ms | 336 ms |
| longest open retention transaction seen (sampled every 10 ms) | 486 ms | 277 ms |
| writer p50 / p99 / max, idle | 0.50 / 12.6 / 86 ms | 0.54 / 12.6 / 116 ms |
| writer p50 / p99 / max, during the pass | 0.91 / 54.6 / 259 ms | 0.73 / 28.6 / 154 ms |

Locks retention held, sampled every 10 ms from `pg_locks` (at most 24 at once): `RowExclusiveLock` on
the tables it deletes from and their indexes, `RowShareLock` on `blok_runs` (the `FOR UPDATE SKIP LOCKED`
pick) and `AccessShareLock` on what it reads. None of the three conflicts with `INSERT`, `UPDATE` or
`SELECT`, so the writer's higher p99 (12.6 ms idle, 29–55 ms during the pass) comes from sharing the
machine's disk and CPU, not from waiting on retention. All 30,000 rows of the running runs stayed. At the default period a pass only has the runs that finished in the last 10 minutes to
delete, so a steady app sees one or two steps per pass.

## Consequences

- An app's schema changes are files in the repository, reviewed and applied once, in order, by whichever
  replica boots first.
- An applied migration is immutable: a fix is a new file.
- The journal, traces and plans of a busy app stop growing without bound.
- **Known limits:**
  - Closed: a span whose trace run row was lost (a failed batch, a full queue) gets a `blok_trace_runs`
    row with an empty `workflow_id`, so a pass ages it (ADR 0031).
  - Closed: `put_plan` renews `created_at_ms` when it is more than a day old, and the engine stores the
    plan it uses again a day after its last write, so a pass never deletes a plan an old replica still
    starts runs with.
  - Closed: a pass deletes completed `blok_dispatch` jobs enqueued before the age and `blok_leases` rows
    past their end (`RetentionReport.jobs`). Pending, running and dead-letter jobs stay.
  - Children of an unfinished parent (`run/start@1`, when it lands) must be kept: the run batch then adds
    `AND NOT EXISTS (unfinished parent)`.
  - On an upgraded Postgres with millions of runs, creating the two `blok_runs` indexes at boot blocks
    writes to `blok_runs` while they build.

## Addendum: migrations for one database (BLOK-163)

Some SQL parses on one database only (`REVOKE`, a Postgres trigger function). A file named
`NNNN_name.postgres.sql` runs on Postgres only and `NNNN_name.sqlite.sql` on SQLite only; on the
other database it is recorded as applied, with its checksum, and nothing runs, so the numbers stay
one sequence and an edit to it still stops the boot. `@blok/audit` 1.1.0 ships the first one.
