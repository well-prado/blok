# ADR 0059: The engine chooses the fast path of a run

Status: accepted (2026-12-23). Issues: BLOK-256, BLOK-257. Builds on ADR 0022 (durable runs), ADR 0027
(steps that commit with the journal) and ADR 0028 (idempotency keys).

## Context

A run was one of two kinds. With no effects it ran without a journal; with any effect it was a durable
run. So a route that checks a body and inserts a row paid for a durable run: about nine round trips and four commits
where NestJS sends one `INSERT`. It wrote 1,113 rows a second against NestJS's 9,274 (BLOK-51).

The journal gives such a route nothing. It exists to finish work that a crash cut in half, and one
commit has no half: either it happened or it did not. Nobody should have to say so in the workflow, since the
engine already knows every node's effects.

## Decision

### A run whose one change is one commit keeps no journal

`RunPlan` now says what a run must keep: nothing, one commit, or a journal. It is **one commit** when all of
this holds for the workflow:

- exactly one step, or one `transaction` block, writes, and its only effects are on the project database
  (none does, when all the workflow does outside is ask);
- the steps before it only compute, read the database or ask an outside service without changing it (`http.read`, `network.read`; BLOK-393), and what comes after it is only pure built-in nodes and `if`/`fail`;
- the write has no `each`, and there is no `undo`, `wait`, `deadline` or parallel write, and the node binds no connection;
- a workflow it calls only reads or computes, all the way down: it counts as a step that reads (BLOK-383). One that writes makes the run durable.

And all of this for the call:

- **the caller waits for the answer** (an HTTP request). A crash before the commit left nothing, and the caller
  sees its request fail, as with any other server. A queue job, a cron, a stream record or an MCP call has nobody
  to see it, so those stay durable (a cron and a channel no longer: see the addendum);
- no idempotency key, no run key, no parent run, no retry by the caller. **A route with `idempotency` stays
  durable**: the key's promise is that a repeated request gets the first one's answer, which needs the journal.

Anything else is a durable run, as before. When in doubt, the plan says journal.

### Failures

| What happens | Result |
|---|---|
| The process dies before the commit | nothing was written; the caller's connection drops |
| The process dies after the commit | the row is there once; the caller's connection drops |
| A passing error (busy database, lost worker) before the commit | the same request goes on as a durable run, with its retries and `202` |
| The database goes away during the commit | `write_outcome_unknown`, never retried |

The last row is new. The database may or may not have stored the write, and only the caller knows whether a
second one would hurt. A durable run reads its journal to find out; this run has none, so it says so. A caller
that must be able to send again uses an `Idempotency-Key` on a route with `idempotency`.

### Every request does less

- **The pool asks the socket, not the server.** sqlx sent Postgres a round trip each time a connection went back.
  The vendored `sqlx-postgres` sees whether bytes or an end of stream arrived, which costs no trip, and does the round trip only
  when an answer is owed. A connection idle for a minute still gets a `SELECT 1`.
- **A step skips the layers that do nothing for it** (`StepLayer::applies`), and shares its contract
  instead of copying its schemas.
- **Templates and conditions are parsed by hand.** A test runs the old regexes and the new parsers on about 150,000 strings.
- **Host middleware wraps the router once** (`blok_server::around`), not each route once per layer.
- **`blokctl` allocates with mimalloc.** glibc's arenas were a fifth of a request's CPU under load.

### Run history has a budget

Every run wrote its history (`blok_trace_runs`, `blok_trace_spans`): at thousands of requests a second that cost as much
as answering them. A run that was never journaled is now written whole, in one statement for the batch.
And past **200 a second per process** the *plain* ones leave no history: a run that succeeded, kept no journal, took under a second and
came with no `traceparent`. Failed runs, slow runs, durable runs and runs inside a caller's trace are always kept.
Of one workflow the second keeps at most a twentieth of the number, or 10 when that is more (BLOK-384): a route polled all day,
well under the budget, was most of a small app's disk.

`BLOK_TRACE_RUNS_PER_SECOND` changes the number, and `all` (or 0) keeps every run. `/metrics` counts every run whatever is
kept, and `blok_trace_writer_runs_left_out_total` says how many were left out. The database counts them too (CLOUD-270), by workflow
and by ten minutes: `total` of the rows of `blok_counters` whose `counter_key` is `blok.trace.left_out:<workflow id>`, kept 8 days.
**Every** run, kept or not, is also counted by how long it took (BLOK-406): `blok_run_durations` has a row per workflow and ten
minutes, a column for each bucket of `blok_workflow_duration_ms`, kept 8 days. The rows left above the budget are mostly the slow and
failed runs, so a percentile taken from them comes out too high; one taken from the buckets is right within a bucket's width.
A process adds to both every 5 s, so a crash loses at most that. OTLP export has its own sampler and
still sees them all.

## Consequences

- A plain write costs one round trip, like in any other framework, with no change to any workflow.
- `/__blok/runs` and the `blok_runs` table no longer list these runs; Studio shows them from the run history, up to the budget.
- Anything that counts rows of `blok_trace_runs` as traffic counts low above the budget. Add the counts above, or use `/metrics`.
- `crates/vendor/sqlx-postgres` must follow sqlx's releases, as `sqlx-sqlite` does.

## Checked

`kill -9` of the server twice and a crash of Postgres twice, in 16 s of writes on 40 connections, no request sent
twice: each of the 71,297 answers `201` was one row, no row was there twice, and the requests cut short got an error or a
dropped connection. `crates/blok-store-sql/tests/tx_block.rs` holds the cases one by one, on SQLite and Postgres.

## Addendum (BLOK-557): crons and channels of one commit

A cron of every second with one `db/write@1` kept a durable run, its steps, its spans and a lease of a day for each tick:
527,000 rows and 196 MB in the app where it was seen. Nobody waits for its answer, but something makes up for a run that was cut short,
which is all the journal was for:

- **A channel** runs again when another replica takes it over, or after `every`.
- **A cron** keeps a mark of the last tick it handled. A tick whose run makes one commit moves the mark **in that commit**, and only
  from the value this replica read. Cut before the commit, nothing was written and the tick is still due; cut after it, the tick is done.
  Two replicas on the same tick cannot both commit: the second one's mark is not there, and its writes roll back.

| What happens to a cron's tick | Result |
|---|---|
| The process dies before the commit | the next poll of any replica runs it, or the latest tick due by then |
| A passing error before the commit | the mark moves alone, and the same run goes on as a durable one |
| The database goes away during the commit | the mark says whether it was stored, so the tick runs again only when it was not |
| The run fails for good | the tick is over, as before |

A cron that does anything else is durable as before, and moves its mark before it runs. The lease of a tick lasts a minute and is renewed
while its run works; the marks, not the leases, keep a tick from running twice.

A tick or a channel's run that **changed no row** is kept in the history once a minute for each workflow (a failed or slow one always,
and every one with `BLOK_TRACE_RUNS_PER_SECOND=all`). `/metrics` and the counters above count them all.

`blokctl check` warns (`busy-cron`) about a cron that fires more often than once a minute and is journaled every time.
