# ADR 0022: Durable runs v2 — runs schedule themselves, every write is fenced

- Status: Proposed
- Date: 2026-12-11
- Scope: Blok 3 Rust core (`blok-domain`, `blok-engine`, `blok-store-sql`, `blok-store-memory`,
  `blok-triggers`, `blok-server`, `blok-cli`)

## Context

ADR 0021 builds the BLOK Cloud control plane on durable runs: one run
per resource, as Ubicloud's strands, with omicron's saga discipline. The gap analysis in
BLOK Cloud's `plan.md` §1 (ADR 0021 and the BLOK Cloud plans now live in BLOK Cloud's private repository) checks today's journal against the 14
rules the control plane needs, with `path:line` for each. About half are met. The ones that are not:

- Runs have no owner and no lease. A process that dies mid-run leaves the row `running` forever; only Studio's
  resume button recovers it.
- Nothing fences a stale writer: two executions of one run may write at once, and step rows are last write wins.
- A resume runs whatever the workflow is now, not the plan the run started with.
- One wake-up slot per run, an unconditional `schedule_wakeup`, and no signals with a name or payload.
- Step retries are in memory and forgotten on a crash; a retried queue job is a new run that repeats its
  finished steps.
- A failed undo is skipped and the run ends `compensated`.
- Host tables are `CREATE TABLE IF NOT EXISTS`, so no column can be added.

## Options

1. **Schedule runs through `blok_dispatch`:** each runnable run is a dispatch item. Rejected: the run's state
   would live in two tables that can disagree, and a claim would need two writes.
2. **Adopt an outside engine** (Temporal, Restate, steno). Rejected: BLOK is the engine; its workflows,
   contracts, `ctx.sql` and Studio are the product.
3. **Runs schedule themselves from `blok_runs`**, as Ubicloud's strand table does, with omicron's append-only
   events and fencing. Chosen.

## Decision

### Runs are their own queue

- `blok_runs` gains `owner`, `generation`, `lease_until_ms`, `next_at_ms` and `attempt`. `next_at_ms` replaces
  `wakeup_at_ms` and `wakeup_step_key`.
- **The claim is one statement:**
  - It picks rows with `next_at_ms <= now` whose lease is empty or expired, in a claimable status (`running`,
    `waiting`, `unwinding`).
  - It sets the owner and the lease, increments `generation` and `attempt`, and writes the backoff of the
    next attempt into `next_at_ms`.
  - Postgres uses `FOR UPDATE SKIP LOCKED`; SQLite runs the same logic in one transaction.
  - If the attempt fails without a write, that pre-written time is the retry.
- **A run started by a caller** (HTTP, cron, queue, `blokctl run`) takes the lease when it is created, so a
  crashed caller leaves a row that the claim picks up once the lease expires. A caller that starts the
  run again once that lease expired (a queue job delivered again) takes it the same way, as the run's
  next `attempt`, which its steps read as `ctx.attempt`.
- **A run that needs no journal takes no lease.**
  - A run needs the journal when its workflow, or a sub-workflow it calls, has a wait, an `undo`, or a step
    whose node declares effects other than `db.read` (or is not a known node). It also needs it when its caller holds it by key
    or retries it (a queue job).
  - Any other run only reads and computes. A crash loses nothing that a new call would not redo, so it
    writes no row, lease, or end. Its trace is still recorded, and the Studio run detail reads it from
    there (`"durable": false`).
  - The flag is computed when the plan is sealed and is not part of the plan hash. A stored plan, read
    back to resume a run, counts as durable.
- **`serve --workers`** runs claimed runs concurrently, bounded by `--max-runs`.
- **`blok_dispatch` stays** the table of the `queue` trigger. A queue job becomes one run across all its
  attempts (`job:<id>`). Each queue is served by its own task, running up to its trigger's `concurrency`
  jobs at once per replica (1 when unset: a handler written for one job at a time stays safe), and the
  crons tick in another, so a slow job holds only its own queue (CORE-21).

### Every write is fenced

- **Claim and fence:** a claim returns `Fence { run_id, generation }`, and every write of that run is
  conditional on it: step outputs, events, undo entries, suspensions and the end.
- **Stale writers:** a stale writer gets `lease_lost` and stops. No `process::exit`: the fence makes a late
  write harmless.
- **Lease renewal:** the engine renews each lease every third of its length. When a renewal is
  refused, the run's future is cancelled. Within the stop margin of expiry, or past it (a busy database, a
  starved or paused process), it asks the journal one last time, and is cancelled when nothing answers
  (BLOK-765). Before a claim, the leases held here that are about to end by the clock are renewed.
- **Step rows are first-write-wins** (`ON CONFLICT DO NOTHING`).
- **Events:** a new append-only `blok_run_events` table records started, succeeded, failed, suspended,
  `undo_started`, `undo_finished` and `undo_failed`, written insert-or-ignore. A consumed signal
  writes no event: its `blok_run_signals` row's `taken_by` is the only record.
- **Retries:** journal writes retry with jittered backoff until they land or the lease is lost. The end of a
  run is never dropped.

### Plans are stored

- `blok_workflow_plans` holds the IR, content-addressed by the SHA-256 of its canonical JSON.
- A run stores its plan hash at start, and replay loads that plan.
- A run written before this ADR has no hash and uses the current workflow, as today.
- `blokctl check` warns when a workflow changes while unfinished runs hold the old hash.

### Suspensions re-check on replay

- `wait: {for}` and `wait: {until}` record their target time once.
- On replay, a wait completes when the time has passed; otherwise it suspends again.
- A run's `next_at_ms` is the earliest target among its pending suspensions, so parallel waits no longer
  overwrite each other.
- `wait` gains an optional `name`, used as its step key instead of the positional `__wait:{idx}`.

### Run keys, signals and child runs are system nodes, not IR entries

- **Run keys:**
  - `run_key` allows at most one unfinished run per key (a partial unique index).
  - Starting a run on a busy key is decided by the caller: `queue`, `skip` or `fail`.
  - A run created with `queue` has status `queued` and starts when the open run on that key ends.
- **Signals:**
  - `blok_run_signals` holds them; `signal` inserts the row and sets `next_at_ms` to now in one statement.
  - Suspending is a compare-and-set: it fails, and the run continues, when a matching signal has already
    arrived.
- **`wait: {event, timeout?}`** consumes a signal and returns `{payload, at}`. A timeout fails the wait with
  `wait_timeout`.
- **`run/signal@1` and `run/start@1`** are system nodes with closed contracts, so the IR and the checker stay
  small and both are versioned like any node.
  - `run/start@1` creates a child run with its own lease and journal. Its id derives from the parent run and
    step, so a replay finds the same child.
  - A child's end wakes a waiting parent in the same transaction.

*As built (CLOUD-33, 2026-12-21):* `run/start@1` takes `{workflow, input?, key?, wait? = true,
onBusy? = queue}`. The child's id is `<parent run id>:<step path>` (an `each` item adds `[i]`), its
input `{"body": input}`, its principal the parent's, and `blok_runs.parent_run_id` (host migration
10) names the parent. `RunJournal::start_child` inserts it unless that id exists, so a replay finds
the same child. The child's end wakes the parent with a signal (`run.ended:<child>`, dedupe
`ended:<child>`) right after its end commits, not in the same transaction: a parent waiting on the
child also holds a safety wake-up one minute out and reads the child's status itself when it wakes,
so a signal lost to a crash only delays it. Waiting is a suspension on the step key + `.child`; an
`each` fan-out suspends on every unfinished child's signal at once. The open-key index only covers
`running`/`waiting`, so a `queued` child is inserted freely; each claim first promotes, per key with
no open run, the oldest queued run to `running` (two replicas promoting one key at once: the index
refuses the second, which the next claim retries).

### Statuses, unwinding and deadlines

- **Statuses:**
  - `running`, `waiting`, `completed`, `failed` and `compensated` keep their meaning.
  - New statuses: `queued` (waiting for its key), `unwinding` (undo steps running; claimable, so a crash
    mid-unwind resumes), `stuck` (an undo failed; `error_text` names the step) and `abandoned`.
- **Abandon:** `POST /__blok/api/runs/:id/abandon {reason}` moves a `stuck` or `failed` run to `abandoned`, and
  records the reason, the principal and the time.

*As built (CLOUD-35, 2026-12-21):* before the first undo the run is set `unwinding` with its error
(`RunJournal::begin_unwind`, fenced). A claim keeps that status and hands the error to the replay,
which takes the stored steps as before and fails every step with effects it has not finished with
that error, so the replay reaches the undos without running the failed step; undo steps are
journaled under `undo:<step>`, so the ones done are not run again. A failing undo is recorded
(`undo_failed`), the other undos still run (they may release money), and the run ends `stuck` with
`<error> (undo of "<step>" failed: ...)`. `abandoned_by` is the Studio principal's subject when
Studio requires a token, else empty. The claim index now covers `unwinding` (host migration 13).
- **Deadlines:** `deadline` on a step records a row in `blok_run_deadlines` when the step is reached. If the row
  is overdue, the worker emits `run.deadline_missed` once; finishing the step clears it.

*As built (CLOUD-34, 2026-12-21):* `Step.deadline` is a duration. Reaching the step inserts
`(run_id, step_key, due_at_ms)` into `blok_run_deadlines` unless the row exists, so a replay keeps
the first due time; the step's end deletes it and, when it had alerted, appends a
`deadline_resolved` event. Each claimer poll calls `Engine::alert_deadlines`: one `UPDATE ...
RETURNING` (`FOR UPDATE SKIP LOCKED` on Postgres) marks overdue rows of open runs as alerted and
hands each to one worker, which logs `run.deadline_missed` and appends a `deadline_missed` event
(detail: the due time). A notification through `@blok/notifications` is left for later. Rows go
with their run in retention.

### Wake-ups are pushed

A `WakeSource` port in `blok-engine` delivers wake-ups:
- **Postgres:** `LISTEN blok_wake`, notified by `create_run`, `signal`, child ends and near suspensions.
- **SQLite:** in process.

The worker waits on the wake source or the poll period, whichever comes first.

*As built (CLOUD-36, 2026-12-21):* instead of a port, one process-wide `blok_engine::wakeups()`
(a `watch` per kind: `runs`, `queue`) that the run claimer and each queue worker select on next
to the poll period. In process, `Engine::signal`, `queue/enqueue@1` and `DispatchStore::enqueue`
wake it. Across replicas, host migration 9 adds Postgres-only triggers: `blok_runs` with no holder
whose `next_at_ms` is within a second (a signal, a suspension already due, a created run) and any
insert into `blok_dispatch` send `NOTIFY blok_wake`, so every path is covered, including a block
or the BLOK Cloud control plane inserting jobs in SQL; `serve --workers` on Postgres listens and
wakes everything once after a reconnect. Child ends are covered by the `blok_runs` trigger once
child runs exist (CLOUD-33). `BLOK_PUSH_WAKE=0` turns it off. Signal to resume, 40 runs over two
replicas: p50 118 ms / p99 920 ms polling only, p50 8 ms / p99 14 ms with wake-ups
([docs/benchmarks/engine-durable.md](../benchmarks/engine-durable.md)).

*Changed (BLOK-298, 2026-12-24):* a `NOTIFY` in a transaction holds a lock of the whole Postgres
server until that commit is on disk, so with a slow disk every commit that queued work waited for
the one before it. The process now sends the wake-up after its commit, in a transaction that writes
nothing, one at a time, folding what arrives meanwhile. Its connections set `blok.wakes = 'host'`,
and the triggers (host migration 23) notify only for other writers: an older replica, `psql`, a
program of yours. A process killed between the commit and the wake-up leaves the job to the poll.
With commits of 5 ms, 32 writers queue 2,061 to 2,154 jobs a second instead of 173.

### Schema changes are migrations

- `blok_schema_migrations (scope, version, name, applied_at_ms)` records ordered migrations.
- Host migrations have scope `host` and are applied at connect under the schema lock.
- Version 1 is the DDL that existed before this ADR, so existing databases upgrade by recording it.
- Apps use the same table with their own scope (BETA-15).

### Defaults

| Setting | Value |
|---|---|
| Run lease | 30 s |
| Lease renewal | every 10 s |
| Stop margin (cancel when the lease has less left, unrenewed) | 5 s |
| Backoff of attempt *n* | `min(2^n, 600) s × random(0.5..1)` |
| Max attempts of a run | contract `retries` of the failing step, else the workflow's `maxAttempts`, else 5 |
| `serve --workers --max-runs` | 32 |
| Poll period when no wake-up arrives (`--poll-ms`) | 1000 ms, unchanged |
| Chaos test | 3 `serve --workers` on one Postgres, 1,000 runs mixing waits, signals and child runs, one process killed with `SIGKILL` every 5 s and restarted |

### Ports

`RunJournal` (`crates/blok-engine/src/ports.rs`) changes as follows:
- `create_run` becomes insert-or-ignore, returning the existing run.
- New methods: `claim_runs`, `renew`, `suspend` (compare-and-set), `append_event`, `signal`, `take_signal`,
  `put_plan`/`get_plan` and `abandon`.
- Every write takes a `Fence`.

`WakeSource` is a new port. Both stay in `blok-engine` with no new dependency. `blok-store-sql` and
`blok-store-memory` implement them, and the conformance suite gets one test per rule of the plan's table.

## Consequences

- A run survives any process death: the claim finds it after its lease, and the fence stops the old owner.
- **Behaviour changes in four places:**
  - a second start with the same run id returns the existing run instead of reopening it;
  - a failed undo ends `stuck`, no longer `compensated`;
  - a queue job's retries no longer repeat its finished steps;
  - editing a workflow no longer changes runs in flight.
- **Studio's resume** becomes "wake now": it sets `next_at_ms` to now.
- **Tests:**
  - The work lands as the Phase 0 tasks of BLOK Cloud's `plan-first-phases.md`
    (Plane CLOUD-23 to CLOUD-39), each one PR that passes the local CI.
  - The fault-injection kit of P0-14 (fail at every step, run every action and every undo twice, lose the
    lease) proves the whole.

*As built (CLOUD-37, 2026-12-21):* `blok_engine::testkit` runs a workflow cleanly, then once per
plan: crash before / after step *k* (the lease is lost, the run resumes once it runs out), step *k*
delivered twice, the lease stolen before step *k*, step *k* failing for good, undo *k* delivered
twice. A `FaultLayer` sits outside the journal (`EngineBuilder::outer_layer`) and a ledger layer
inside it records each handler call of a step with effects; the run must end as the clean run did
(status and output shape: fresh ids differ), refuse a resume once completed, call no handler twice
for one step key and fail no undo. `blokctl test --faults <wf>` runs it on a project's real nodes;
`crates/blok-store-memory/tests/fault_kit.rs` shows it catches a journal that forgets steps. The
chaos test is `crates/blok-cli/tests/chaos_durable.rs` (`scripts/resilience/run.sh chaos`):
three replicas, timers, signals sent while replicas die and fan-outs of three child runs each, one
replica killed every 2.5 s; 60 runs of each kind and 8 kills: all 360 runs completed, no doubled
run or charge (child runs taken over by another replica: 27 of 180).
- **Cost:** about 15 more columns and 5 tables, one more statement per claim, a renewal per running run every
  10 s.

*Fewer reads (PAG-68, 2026-12-21):* before running a step the engine asked the journal for its stored
result, one round trip per step. In a run's first generation the answer is always no, since every resume
and claim raises the generation, so `DeferredJournal::recorded_step` answers it without the store, once
per step; a step asked for again, and any later generation, still reads it. A transaction block whose
journal is in another database keeps the read, because nothing fences its commit. Measured on Postgres
16 with 100 payments of six steps (`pg_stat_statements`): 17 journal statements per payment before, 13
after. The TLA+ model skips the read too, and its mutation `unread-replay` (no generation reads) breaks
`NeverRerun`.

*A refused start is not a start (BLOK-259, 2026-12-24):* a node whose service takes no idempotency key
sends only when `ctx.stepStarts` is 1. A 429 also counted as a start, so the retry of a durable run saw 2 and
gave up on a message that never went out. The contract now names the errors that leave nothing behind,
`"nothingDone": ["rate_limited"]`, and `count_step_starts` leaves out a generation whose fenced `failed`
event carries one.

- **Named by the contract, not guessed from `rate_limited`:** a node that makes two calls may be refused on
  the second after the first went through. Only its author knows, so a node that says nothing counts as before.
- **The host counts, not the handler:** a `ctx.lastError` would hide an older start that crashed. One
  crash or timeout keeps the count above 1 for good, whatever came after it.
- `blokctl check` refuses a code that is not `retryable`, `timeout` and `worker_lost` (the call may have acted),
  and an idempotent node (it retries in place, where only the last try's error is recorded).
- `http/request@1` lists `http_busy` and `http_unreachable`.
- The TLA+ model has the refused call, and its mutation `settle-any` (an error raised after acting settles
  its start) breaks `OneFirstStart`.

*A start the host refused is not a start either (BLOK-261, 2026-12-24):* `nothingDone` covers what the handler
raises. A refusal by the host itself, before it calls the handler, was still counted: a spent `budgets` entry
(`rate_limited`, "Nothing was sent") on a step of `http/request@1`, whose `nothingDone` does not name that code,
made the retry answer `http_lost` without sending. The journal layer now knows whether the handler was called
(a flag the innermost call raises) and, when it was not, appends `not_run` after `failed`; `count_step_starts`
leaves out a generation that has one, whatever the contract lists. Like `failed`, the event is fenced, and a
`not_run` that was not written only leaves the start counted.

*A retry waits what the refusal asked (BLOK-262, 2026-12-24):* a run's retries came 1, 2, 4 and 8 s apart, so
five attempts were spent in half a minute while a 429 asked for a minute and a budget for hours, and the send
was given up like before. An error can now carry `retryAfterMs` in its details (`BlokError::with_retry_after_ms`):
the budget sets it, `http/request@1` reads a 429's `Retry-After` (seconds), and a JavaScript or Python handler
sets `err.retryAfterMs` / `err.retry_after_ms` on a retryable error. `release_run` then moves the run's
`next_at_ms` to that time when it is later than the backoff, up to a day. A queue job whose run was released
with a wait goes back with `run_after_ms`, and a stream record waits at least as long.

- Done since (BLOK-266): every handler language sets the wait (ADR 0019), and a `Retry-After` given as a date
  counts from the answer's own `Date`.
- Residual, by design: a wait longer than a day is cut to a day; each try still counts toward the attempts.

*One generation, one pass (BLOK-267, 2026-12-24):* everything above counts by generation, and `start_run` moves
the generation only when the lease is free. A run its caller starts again (a queue job, a stream record) was held
under the engine's name, so a delivery that stopped without giving the run back (its job's claim was lost, which
drops the call mid-step, or the journal refused `release_run`) left a live lease the same engine's next delivery
walked into: same generation, whose second `started` is not written (the events' key) and which reads
`stepStarts` 1 in generation 1. A send that went out was repeated. Such a run is now held under a name of its
delivery alone, so that next delivery gets `lease_lost` like one on another replica, keeps its claim, and takes
the run as a new generation once the lease runs out (30 s by default). A claimed run is untouched: the claim
moves its generation before it runs. The TLA+ model always assumed a new pass is a new generation.

*`http/request@1` and "nothing was done" (BLOK-263, 2026-12-24):* since BLOK-259 `http_busy` and
`http_unreachable` let a POST without `idempotencyHeader` go out again, so both must be certain. Two were not:
a 408, which some services answer when their own processing ran out of time, is now `http_lost` for a request
that is not safe to repeat; and a hop that could not connect after a redirect (or too many redirects) is
`Lost`, not `NotSent`, since the first receiver answered the request (a POST answered 303 was taken). The host's
client follows redirects itself, hop by hop, for every call, so it knows which hop failed.

*A run stops when asked (BLOK-416, 2026-12-26):* a run could only be abandoned after it had failed. `cancel_run` writes the request on the
run (host migration 26: `cancel_reason`, `cancelled_by`, `cancel_at_ms`, `cancel_undo`), so any replica takes it and nothing has to
reach the process that holds the run.

- **A run nobody holds** (waiting, queued, released for a retry, or past its holder's lease) becomes `unwinding` in the same statement, with a new
  generation and `run_cancelled` as its error. From there it is the unwinding of CLOUD-35: a claim resumes it, after a crash too.
- **A run under way** keeps its lease. The journal refuses its next `started` event, in the statement that would write it, so a step with effects either
  started before the request or never does. Steps without effects write no `started`: the watchdog that renews the lease reads the request and
  raises a flag they look at.
- **The handler that is working is not interrupted.** It may have acted already, and its result is needed for its undo.
- **New status `cancelled`:** ended, never claimed, deleted by retention like the others. Not `compensated`, which says a step failed: lists, metrics and alerts
  must tell them apart. A failing undo still ends `stuck`.
- **Descendants** get the same request in the same transaction. A child cancelled alone ends its parent's wait with `child_failed`.
- **By key** the open run is meant, else the oldest one queued behind it. `run/cancel@1` records `<run>:<step>` as who asked, and a replay of that step answers the
  run it already stopped instead of the key's next holder.
- **The caller's own retry** (a queue job, a stream record) of a run that is unwinding now only goes on undoing. Before, a redelivery could start its steps again.
- The conformance suite (`conformance/cancel.rs`) runs on memory, SQLite and Postgres; the fault kit stops the saga before each step.

*A run runs again with its input (BLOK-417, 2026-12-26):* `resume` goes on with a failed run on its own plan, so it cannot take a fix, and a
completed run could not run again at all. A rerun is a new run with the first one's input and caller, linked by `retry_of` and `retried_by`
(host migration 27). It never touches the first one.

- **Only ended runs.** An open run would act twice at once: `run_not_finished`.
- **The workflow of now** unless `original` is asked for, which takes the plan the first run kept.
- **Secrets.** An ended run no longer has them, and `[REDACTED]` would reach a provider as if it were a value. The places the workflow reads are
  refused with `input_not_kept` and can be given in `fill`; headers and cookies it does not read are dropped. `neverStore` headers cannot be given, since the new run is stored.
- **Once per key.** The id of the new run is a hash of the first run and the `Idempotency-Key`, so two replicas asked at once make one. In a batch the key is
  the first run itself.
- **The HTTP idempotency key is not copied:** its answer stays the first run's. A business `key` is, so the new run queues behind whoever holds it.
- The process that is asked holds the lease and runs it; `blokctl rerun` leaves it for a worker.

*A wait that goes on (BLOK-420, 2026-12-26):* `onTimeout: "continue"` returns `{payload: null, at, timedOut: true}` where a wait failed with `wait_timeout`. That the
time ran out is written in the journal under `<wait>:timed-out` before the run goes on, so a replay takes the same path even if the signal has come since; the next wait
for that event takes it. `event` and `timeout` are templates: `@blok/approvals` waits for `approval:<id>`, so two questions in one run never take each
other's answer. The block keeps its own row as the truth: the signal only wakes the run, and of an answer and the end of the time, the first `UPDATE` of an open row wins.

*A run has a time limit (BLOK-421, 2026-12-26):* each step and each wait could have a limit, the whole run could not. `timeout` on a workflow counts from
`created_at_ms`, so a crash, a retry or another replica never starts it again.

- **Two counts.** `total` is the clock on the wall, the time in line for a key included. `running` leaves out waits and the line: the journal adds what the run spent
  there to `waited_ms` (host migration 31) when it goes on, in the statement that claims it.
- **Nothing is cut in half.** A step under way goes on to its end, as when a run is stopped, and the next one never starts. If the last step ends late the
  run is complete: its work is done, and undoing it would be worse than being late.
- **It ends like a stop, but it is a failure:** no `onError` and no `catch`, the undos run, and the runs it started are cancelled. The status is a failure's, with the
  code `run_timeout`, since a limit that passes is something to look at.
- **A waiting run is woken for its limit:** its wakeup is the earlier of the wait's own end and the run's.
- **A workflow called as a step runs in its caller's time.** Its own `timeout` counts only when it is a run of its own.
- `resume` of a run that timed out times out again, since its age is the same. `rerun` makes a new run with a new clock.
- The conformance suite (`conformance/timeout.rs`) runs on memory, SQLite and Postgres.

*A working step hears that its run was stopped (BLOK-463, 2026-12-27):* a handler that worked for ten minutes went on for ten minutes after the run was asked to stop.

- **It is told, not cut.** `ctx.signal` in JavaScript, a `context.Context` in Go, a `CancellationToken` in C#, a question in the others (ADR 0019). A handler that does not look ends as
  before, and what it returns is what its undo gets.
- **At once in every replica.** The watchdog looks only a third of a lease later (10 s). The store that wrote the request now also tells the runs of its own process, and on Postgres every
  replica, on the channel `ctx.kv` already listens to. A lost notice costs those 10 s and nothing else.
- **A run stopped during its last step no longer completes.** That step may have ended early because of it, and half a result would have looked whole. It is undone and ends `cancelled`.
- **A step that throws after the request** ends the run as `cancelled`, with no retry and no `onError`: whatever it says, it gave up because of the request.

*What a run read is stored before it acts outside (BLOK-751, 2026-12-30):* the results of steps without effects wait for the run's next durable write. The `started` event of a
step with outside effects was written without them, and only its end took them along. A run read an order as `new`, called a service that made it `old`, and its process died before the
answer: the replay read `old`, skipped the `if` for a new order and ended `completed`.

- **They land with `started`.** On Postgres in the same statement, on SQLite in the same transaction, as a step that writes the project database already did (BLOK-218). The step's end then has
  fewer rows to write, so a run makes as many commits as before.
- **Branches beside count too.** Asking the secrets, the budgets and the idempotency store takes a while after `started`. What a branch finishes reading meanwhile is stored by the last layer
  before the handler, on every try (`settle.rs`). That is a write more, only when there is such a read. Branches take turns, so two do not write the same reads.
- **Undos.** An undo is a step like any other, so it stores what waits as it starts. A read that failed leaves no result to store, so a run that began to undo never completes on a
  replay, even when that read goes well now: it goes on undoing. Before, it could end `completed` half undone.
  The same holds for a run stopped with `run_never_ended` after all its steps were done, its process having died each time before it could end: it could still end `completed`, and is now
  undone and ends `compensated`, as BLOK-250 meant.
- **What it does not promise.** A read that ends in one branch while an effect of another is already under way may come before or after it, as always, and a crash may read it again.
  The writes of a `transaction` block, or of a step that writes the project database, show when they commit; a read that ends beside them before that commit is such a read.
  On SQLite a power cut, unlike a crash of the process, may still take the last commits (`synchronous = NORMAL`).
- No column and no format changes, so runs of the version before resume, and an older version resumes the runs of this one, with the old gap. A run whose process died in that gap before the
  upgrade has lost what it read.
- `crates/blok-store-sql/tests/reads_before_effects.rs` draws workflows and kills each at every point, on SQLite and Postgres. The cost is in
  [docs/benchmarks/engine-durable.md](../benchmarks/engine-durable.md).

*A failure that led to something stands (BLOK-752, 2026-12-30):* a step that failed for good left nothing in the journal but, for one with effects, a `failed` event no replay read. Its `onError`
sent an alert and the process died: the replay tried the step again, which went well, and the run ended `completed`. A `wait` in the `onError` did the same without a crash.

- **What is stored.** The error, under the step's key and `~failed`, once `will_retry` says no try is left. An error that suspends, cancels or times out the run is never stored, nor one of a run
  that only undoes. An item of an `each` with `concurrency`, a `transaction` block (as a whole: it rolled back) and an `event` wait that ran out have a row of their own, since a branch beside
  them may act by then.
- **When.** It waits in memory like the result of a read and lands with the run's next durable write: the `started` of the effect it led to, a wake-up, a release. No commit is added. A run that
  ends first does not store it.
- **On a replay** the step does not run. The replay walks the workflow it called only to find its undos, as a run that unwinds does, then goes on with the `onError` and fails with the same error, no
  longer retryable. In an `each` whose item failed, the items that had begun beside it go on, as they would have without the crash, and no other starts.
- **No query more.** `finished_steps` answers every `~failed` row whatever its limit, so a step that did not fail is known without asking. Only the
  replay of an `each` whose item failed asks once more, for the run's events, to know which items had begun.
- **Only while the run is open.** An end that is not `completed` deletes the rows in its own commit. Going on with a failed or stuck run (`/resume`, a dead letter put back) tries its failed steps again.
- **What the row holds.** What a `catch` stores: the whole error, text and details included, until the run ends. Of a step with `neverStore` only the code, node and times. A workflow with
  `neverStore` is not resumed and stores none.
- **What changes without a crash.** The `onError` meets a passing error: the next attempt goes on with the `onError` alone, where it also tried the failed step again and could end `completed`. One
  branch failed for good and another is retried: the first is not tried again with it, and the run ends with its error. A `wait` in the `onError` no longer has the step tried again as the run wakes.
- **Undos.** An undo that failed for good is not tried again by a crash: the run ends `stuck`, as without the crash.
- **For a second chance** on purpose: `"retries"` on the step, for an error its node lists in `retryable`, or `/resume` of the run that ended `failed` or `stuck`.
- **Versions.** No column changes. An older version does not know the rows and tries the step again, as before; runs it stored have none. If an older version also ends such a run, its rows stay, and
  going on with that run by hand on this version fails with the old error; `rerun` it instead.
- The crashes are in `crates/blok-store-sql/tests/reads_before_effects.rs`, the rest in `failures_stand.rs`.

## Not decided here

- Whether `blok_run_events` replaces `blok_trace_spans` for Studio's timeline, or only feeds it.
- Retention of finished runs, events and plans. Today nothing is deleted.
