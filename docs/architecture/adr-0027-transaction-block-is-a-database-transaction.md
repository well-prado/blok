# ADR 0027: A `transaction` block is one database transaction

- Status: Accepted
- Date: 2026-12-13
- Scope: Blok 3 Rust core (`blok-engine`, `blok-store-sql`)

## Context

The payment gateway built on BLOK 3 (`~/Projects/blok-pagamentos`, README §6,
gaps 1 and 2) moves money with `ctx.sql`. Two things were missing:

1. A workflow `transaction` block was only a checker scope. The engine ran its
   steps one by one, each `ctx.sql` list in its own transaction: a failure in
   the third step left the first two steps' writes committed.
2. A `ctx.sql` list could not check how many rows a statement touched, so a
   guard such as `UPDATE accounts SET balance = balance - $1 WHERE id = $2 AND
   balance >= $1` could not stop the list when it matched nothing. Every guard
   had to be a database constraint that raises.

The resilience scenarios (`crates/blok-cli/tests/resilience_*.rs`, real
`blokctl serve` replicas killed with SIGKILL) found two more:

3. A step's `ctx.sql` list committed on its own, and the step's journal row was
   written after the handler returned. A process killed between the two left
   the write without its row, and the replay ran the step again: 300 queue jobs
   and 6 kills wrote 5 charges twice.
4. A durable run released for a retry, or stopped by a lost lease, answered its
   caller with the plain error (a 500), though a worker later finished it. A
   client told "500" may retry and pay twice.

## Decision

### 1. The block holds one transaction

When a workflow reaches a `transaction` block and the engine has a database
(`EngineBuilder::sql`), it opens one transaction (`SqlGateway::begin`). The
transaction takes its connection, and begins (SQLite `BEGIN IMMEDIATE`), at the
first `ctx.sql` list, not before. Every `ctx.sql` list a step inside the block
makes, in any language and in sub-workflows the block calls, runs on that
connection:

- each list runs in a savepoint, so a list stays all-or-nothing, and a list
  that fails (and that the handler catches) leaves the transaction usable on
  Postgres exactly as on SQLite;
- a `db.read` node reads the block's own uncommitted writes and cannot write
  (SQLite `PRAGMA query_only`; Postgres `SET LOCAL transaction_read_only` in a
  savepoint that is rolled back after);
- the block commits when its last entry ends, and rolls back when any step
  fails (a step's `onError` runs first, inside the block, and its writes roll back with it).

A block inside a block joins the outer one. Without a database the block runs
as before: there is nothing to hold together.

Inside a block the engine refuses, at run time, a node that declares any effect
other than `db` / `db.read` (`transaction_effect`), and any `wait`
(`transaction_wait`): a rollback cannot undo a network call or a signal, and a
transaction cannot stay open across a suspension. `blokctl check` refuses the
same before anything runs: any `wait`, and any node in the block that declares
an effect other than `db` / `db.read`. The check does not see the effects of a
sub-workflow called from the block; the run-time refusal covers those.

### 2. What the journal records, and what a crash does

The journal writes of the block's steps (their outputs, the error of a step that
failed inside it, their `undo` records and their `started` / `failed` events)
are held in memory while the block runs and written **inside the block's own
transaction**, just before `COMMIT`, under a marker row
`<block prefix>:__committed` (for a top-level block, `t<index>:__committed`).
The marker goes first and must be new: if the run's fence moved on, or an
earlier holder of the run already committed this block, the insert finds
nothing to write and the block rolls back with `lease_lost`.

So the block is either whole in the journal or absent:

- **crash before the commit**: the transaction dies with the connection, no
  row of the block exists, and the replay runs the block again whole;
- **crash after the commit**: the replay finds the marker and answers every
  step of the block from the journal (its output, or its stored error), never
  running a handler again; a step the committed block never ran fails the
  replay (`unexpected`) instead of writing outside the block;
- **a commit whose answer was lost** (the connection dropped on `COMMIT`): the
  engine reads the marker; present, the block committed.

Before the block starts, the run's deferred effect-free results are written,
so the block never commits before the inputs it used. A block that rolls back
leaves no undo behind (its in-memory undos are dropped too) and its events are
appended after the rollback, so the run's history still shows what ran.

This needs the journal and the database to be one store, which is what
`blokctl serve --db` and `blokctl dev` wire (the engine checks they are the same
object). With a separate journal (`dev --memory`, where nothing survives a
crash anyway) the engine commits first and then writes the block's rows.

### 3. `expect` on a `ctx.sql` statement

```json
{ "sql": "UPDATE accounts SET balance = balance - $1 WHERE id = $2 AND balance >= $1",
  "params": [1000, "acc_1"],
  "expect": { "rows": 1 } }
```

A statement with `expect` must touch exactly `rows` rows: the rows it changed
(`INSERT`, `UPDATE`, `DELETE`) or returned (`SELECT`, `RETURNING`). Otherwise
the whole list rolls back and fails with `sql_expect_failed`, a business error
that is never retried. A list with an `expect` always runs in a transaction,
even with one statement. Unknown keys inside `expect` are refused.

Postgres reports the count per statement. SQLite reports a `SELECT` with the
count of the last write before it (`sqlite3_changes`), which would let a guard
pass on a stale number, so on SQLite a statement with `expect` is counted by
`total_changes()` around it (two extra statements, only when `expect` is set);
writes made by triggers count there, so a trigger can only make the check
stricter.

A node that lets `sql_expect_failed` reach its workflow declares it in its
contract `errors`, like any business error, and the workflow maps it to an
HTTP status. A handler may also catch it and throw its own code
(`insufficient_funds`).

`{ "sql", "params" }` objects reach the host as written, so the JS, Bun and
Python shims pass `expect` through with no change.

### 4. A step that writes the database is a block of its own

Outside a block, a step of a durable run whose node declares `effects: ["db"]`
runs the same way, as a block of one step: its `ctx.sql` lists join one
transaction, begun at its first list, and its journal row (its output) is
written inside that transaction just before `COMMIT`, as the marker. Its
`started` event is written before it runs, as before, and its `failed` event
after the rollback.

- **crash after the write, before the row**: the transaction dies with the
  connection; nothing of the step exists, and the replay runs it once;
- **crash after the commit**: the replay answers the step from its row;
- **a step that fails**: its writes roll back. An `idempotent` node retried in
  process by its contract's `retries` re-runs in the same transaction, as its
  contract allows; a durable retry of the run starts from nothing.

This needs the database to be the journal's store (`serve --db`, and
`.blok/dev.sqlite` in `blokctl dev`). The engine tells by
`SqlGateway::store_addr`, which a decorator of the database (the `metrics`
module's timer) forwards to the store under it: comparing the gateway object
itself saw the decorator, so with `metrics` on every durable `db` step and
every block committed before its journal row. **With the app database in
another store than the journal, the duplicate write stays open**: nothing can
commit both at once, so a step's writes commit on their own and its row after,
as before this ADR, and a crash between them runs the step again on replay. The answer for
that case is an outbox in the app database: the step's writes and a row naming
its run and step key commit together there, and the replay reads that row
before running the step again. It is not built here; until then such a node
keeps its writes idempotent (a unique key made from the run and the step).

A node that also calls an outside service (`effects: ["db", "http"]`) holds the
transaction, its connection and its row locks across that call when its
`ctx.sql` comes first (see Numbers). Such a node calls the provider first, with
an idempotency key, and writes its answer last: the lock then lasts only the
write and the commit, and a crash before the write repeats only the call, which
the provider deduplicates.

### 5. A run that stops without ending answers `run_retrying`

A durable top-level run that stops without ending answers its caller with
`run_retrying` (`blok_engine::CODE_RUN_RETRYING`) instead of the error that
stopped it: the run will still finish on a later attempt (a worker claims it,
or the caller re-runs it with `caller_retries`), so its caller must not start
it again. That is the case when the run was released for a worker to retry,
when it lost its lease (from a step or from the lease watchdog), and when the
journal write that ends it (release, undo or final status, success included)
failed. A queue job (`caller_retries`) gets `run_retrying` too: the queue keeps
its claim only when the cause is `lease_lost` (another replica holds the run),
and frees the job at once for any other cause. The engine counts the job's tries
by the run's own attempts, so a claim that only waited uses none up.

```json
{ "code": "run_retrying", "category": "<the cause's>", "retryable": <the cause's>,
  "node": "<the cause's>",
  "details": { "runId": "run_…", "cause": "store_sql_error" } }
```

The category, `retryable` and node stay the cause's (`ErrorCategory` has no
"retrying" kind). The HTTP trigger maps it to `202 {"status": "retrying", "runId": …}`
(done in `blok-http`, apart from this ADR). A run that ends failed, or that
suspends at a `wait`, answers as before.

### 6. A refusal that keeps its writes

Rolling back a failed step is wrong for a refusal that is itself something to
record: a login try that spends one of a code's five attempts, a session ended
because its spent refresh token came back. `@blok/auth` wrote those and then
threw, so §4 took them back and the limits did not hold (BLOK-236).

A node's contract lists such errors:

```json
{ "errors": ["invalid_code"], "effects": ["db"], "keepsWrites": ["invalid_code"] }
```

A step that ends with one of them commits its writes, with its `failed` event
and the error under `<step key>#error` in the same transaction, and still
fails. A replay after a crash reads that error and does not run the node again.
If the commit fails, the step fails with the database's error instead, so a
refusal that did not count is never answered as one that did. Any other error
rolls back as before.

`keepsWrites` names declared errors that are not `retryable` (each retry would
write again), on a node with the effect `db`. Inside a `transaction` block the
block still rolls back whole; `blokctl check` warns there (`kept-writes`, ADR
0041). `blokctl test` calls a node in a transaction of its own with the same
rule, so a write lost to an error fails the node's test.

## Consequences

- On SQLite the store has one connection, so a block (or a step that writes)
  holds it from its first list to its commit: every other run's journal and SQL
  work waits for it, and its own run cannot renew its lease meanwhile. It must
  finish well within the lease (25 s of the default 30 s), or the run stops and
  the transaction rolls back. On Postgres it holds one pooled connection.
- A step that writes holds its connection from its first `ctx.sql` list until
  the step ends, including whatever the node does after the list (a call to a
  provider). On Postgres that is one of the pool's 10 connections per replica
  for that time; on SQLite every other writer waits. Put a node's `ctx.sql` at
  its end, after its slow calls, or split the slow call into its own step.
- A block on Postgres takes row locks in the order its steps write; two blocks
  that update the same rows in opposite orders can deadlock, and Postgres fails
  one of them. Update rows in one order (the ledger already orders by account
  id).
- In-process retries of an `idempotent` node inside a block re-run it in the
  same transaction, as its contract allows.
- The cost of a block is one `BEGIN`/`COMMIT` around its steps, a savepoint per
  list and one read of the marker before it starts; the journal writes of its
  steps ride the block's commit instead of committing one by one. Measured in
  the "Numbers" section below.

## Numbers

Measured on 2026-12-13 on an Apple Silicon Mac under heavy load from other
builds (load average 55 to 100), debug build, SQLite file and Postgres 17 on
localhost; two rounds each, ranges below. "Before" is the same steps with the
journal in a second store, which is how steps ran before this ADR.

`transaction_block_cost` (`crates/blok-store-sql/tests/tx_block.rs`, ignored;
`cargo test -p blok-store-sql --test tx_block -- --ignored --nocapture`), one
run of two `db` steps (a debit and a credit with `expect`), 300 runs after 30
of warm-up, p50:

| shape | SQLite | Postgres |
| --- | --- | --- |
| two steps, before | 2.58 to 2.74 ms | 3.20 to 4.48 ms |
| two steps, each its own transaction (§4) | 2.61 to 2.88 ms | 3.27 to 4.78 ms |
| the two steps in a `transaction` block | 2.10 to 2.28 ms | 2.74 to 3.66 ms |

A step's own transaction costs 1 to 7 % at p50; a block is 15 to 18 % cheaper
than its steps alone, since its journal rows ride one commit.

The held connection, 256 runs, 64 at once, of one step that writes and then
waits 20 ms (runs per second):

| write | SQLite before | SQLite now | Postgres before | Postgres now |
| --- | --- | --- | --- | --- |
| a row of its own (`INSERT`) | 307 to 523 | 31 to 40 | 386 to 444 | 283 to 286 |
| one hot row (`UPDATE` of one account) | 210 to 396 | 33 to 41 | 322 to 426 | 35 to 41 |

On SQLite every step that writes now runs one at a time for as long as the
node lasts after its first list. On Postgres the pool's 10 connections bound
it, and a hot row's lock is held until the step commits, so steps that update
one row run one at a time. A node with its `ctx.sql` at its end holds almost
nothing; one that waits on a provider after its write pays this.

Pool pressure on Postgres (`pool_pressure`, load average 5), 512 runs of one
durable `db` step that inserts its own row and then waits; "before" splits the
same connections in two pools (journal, `ctx.sql`). The first `ctx.sql` time is
the step's wait for a connection. No run failed and no acquire timed out (sqlx
waits 30 s):

| pool | at once | step waits | run p99 before | run p99 now | first `ctx.sql` p99 now | runs/s before → now |
| --- | --- | --- | --- | --- | --- | --- |
| 8 | 64 | 0 ms | 43 ms | 59 ms | 22 ms | 1822 → 1322 |
| 8 | 64 | 20 ms | 102 ms | 252 ms | 178 ms | 810 → 287 |
| 8 | 256 | 20 ms | 216 ms | 945 ms | 811 ms | 1371 → 279 |
| 8 | 256 | 200 ms | 379 ms | 6.65 s | 6.36 s | 778 → 39 |
| 32 | 64 | 0 ms | 74 ms | 119 ms | 27 ms | 1334 → 1338 |
| 32 | 64 | 20 ms | 65 ms | 100 ms | 38 ms | 1296 → 776 |
| 32 | 256 | 20 ms | 255 ms | 347 ms | 216 ms | 1128 → 743 |
| 32 | 256 | 200 ms | 390 ms | 1.78 s | 1.46 s | 768 → 145 |

Throughput tops out at pool size / time the step holds its connection (8 / 0.2 s
= 40 runs/s). A wait passes sqlx's 30 s acquire timeout once more than about
30 s × that rate of steps wait at once (1,200 at a pool of 8 and 200 ms).

Row locks across an outside call (`lock_across_an_outside_call`): a node with
`effects: ["db", "http"]` updates a row and then waits as on a call to a
provider; another writer of that row waits:

| call | SQLite before | SQLite now | Postgres before | Postgres now |
| --- | --- | --- | --- | --- |
| 200 ms | 0.05 ms | 204 ms | 3.1 ms | 203 ms |
| 1 s | 0.03 ms | 1.002 s | 0.17 ms | 1.002 s |

`resilience_queue_kill` (branch `resiliencia`, real `blokctl serve --workers`
replicas on Postgres, `@blok/queue`, 300 jobs, 6 replicas killed with SIGKILL
mid-job): before, 4 charges written twice (the resilience session saw 5 in its
own run); with §4, 0, all 300 runs completed once, drained in 89.1 s against
84.8 s before.
