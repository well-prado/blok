# ADR 0083: Runs that store no values, and reads that leave no run each

Status: accepted (2026-12-29). Issue: BLOK-750. Builds on ADR 0022 (durable runs), ADR 0027 (`transaction`),
ADR 0028 (idempotency keys), ADR 0030 (`redact`, `neverStore` for headers) and ADR 0059 (runs without a journal).

## Context

A durable run stores its request, each step's output and its answer. An app that handles other people's files cannot
have that: in Claudio a 57 KB attachment became 76 KB in `blok_runs` and `blok_run_steps`, with its address, and stayed
there after the person deleted it. `redact` hides values by key name, and `neverStore` in blok.json covers request headers only.

Apart from that, a route polled every second, or a cron that finds nothing new, left a row in the history for each pass:
79 MB a day for one subscription, 20 MB an hour for another reader. ADR 0059 leaves most of these out, but only when the
engine can tell; when a node declares more than it does, nobody hears that every pass is journaled.

The journal is there so that a run goes on after a crash and never acts twice. A value that is not stored cannot be read
again, so this ADR says exactly what a run gives up.

## Decision

Both are written in the workflow. Without them nothing changes.

### `"neverStore": true`, on a workflow or on a step

The host keeps the state, times, sizes in bytes and error code, and none of the values.

| Where | What is kept |
|---|---|
| `blok_runs` | input and output as `{ "$blokNeverStored": { "bytes": n } }`; the error as its code and node, without its message (workflow only) |
| `blok_run_steps`, `blok_run_undos` | the same marker for a step with effects; no row at all for one that only reads or computes |
| `blok_trace_spans` | state, duration, error code and the two sizes, whatever `observability.keepValues` says |
| `blok_run_failures`, `catch`, events | the error's code and node |
| Logs | the host's lines about the error carry its code; `ctx.log` lines keep level, step and size, not text or fields |
| `blok_idempotency` | the request's SHA-256, as always, and the answer's status, not the answer |

On a workflow it covers its request, answer and every step, those of a workflow it calls included. On a step it covers what
that step returns, its error and its lines. A step that calls a workflow with `neverStore` is one such step. The caller
always gets the real answer and the real error.

**What happens on a crash, a retry or a replay**

| | On a step | On a workflow |
|---|---|---|
| The process dies | the run resumes. A step that only reads runs again; one with effects never does | the run is not resumed. A worker ends it `failed` with `input_not_kept` once its lease is over (30 s) |
| A later entry reads the output of a step with effects that ran before the crash | the run fails with `output_not_kept`, and what came before is undone | (not resumed) |
| Nothing reads it | the run goes on | (not resumed) |
| A retryable error | tried again, as ever | fails at once with that error: the caller, or the next tick, asks again. A node's own `retries` inside the step stay |
| `ctx.stepKey` | the same on every try | the same inside its only try |
| `wait`, `undo` | allowed; what an `undo` reads must be stored | refused |
| `transaction` | commits with its marker, as ever | the same |
| `Idempotency-Key` | as ever | a repeat never runs again: it gets 409 `answer_not_stored`, with the status the first one had |
| An approval (`approvals/ask@1`) | allowed around it | refused: it waits |
| Running again (`blokctl rerun`, Studio) | as ever | refused with `input_not_kept` |

So a workflow with `neverStore` acts **at most once**, and a crash can leave it half done. Its marker rows say which steps with effects
were done. When half done is not acceptable, put `neverStore` on the steps that hold the content, and pass a reference in the request.

**Refused when the project loads** (`check`, `dev`, `serve`), on a workflow with `neverStore`:

- `wait` and `undo`, here or in a workflow it calls;
- the triggers `queue`, `stream`, `runs` and `release`, and `mcp` with `idempotent`: BLOK starts or answers these from a stored row,
  and the queue, its dead letters and the stream keep the body by nature. Queue a reference;
- a tag that reads anything but `auth` and `env`, and `refused` on its trigger, which hands the body to another workflow;
- an `if`, `each`, `until`, `wait` or `undo`, or a call of a workflow, that reads what a step with `neverStore` **and effects** returned: a resumed run
  could not tell which way it had gone. One that only reads runs again, so it may be read anywhere;
- a tag, or the result of an `idempotent` tool, that reads a step with `neverStore`.

`run/start@1` refuses such a workflow with `invalid_input`: a worker would start it from a stored row. A child whose answer was not stored
fails the step that waits for it with `child_failed`. Both are errors the node always declared: a new one would stop every app whose route maps its errors.

**Warned by `check`**, rule `stored-copy` (`"verifyAllow"` accepts it): a step without `neverStore` that reads a step with it, so what it returns may
be a copy; and a step that hands what it reads to a table BLOK keeps (`queue/enqueue@1`, `stream/append@1`, `run/start@1`, `run/signal@1`).
Rule `not-resumed`: a workflow with `neverStore` and two or more steps with effects, which a crash can leave half done.

### `"continuous": true`, on a workflow

For a route read over and over, or a cron that mostly finds nothing.

- **Refused when the project loads** if its runs would be journaled: it may read, compute, ask outside (`http.read`, `network.read`)
  and make one commit on the project database. The message names the step that breaks it. The triggers above and `idempotency` are refused too.
- A pass that changed nothing, and one that failed as an earlier one did, is kept in the history **once a minute** for each workflow and error
  code, slow ones included and whatever `BLOK_TRACE_RUNS_PER_SECOND` says. One that changed something is kept under the usual budget.
- Every pass is still counted: `/metrics`, `blok_run_durations` and the left-out counters (a row for ten minutes, not one for each pass).
- A passing error never turns the pass into a durable run. The caller gets the error; a cron waits for its next tick.

## Measured

`blokctl serve` on SQLite, one request at a time, a debug build on a busy laptop, so the times compare the rows and nothing else.
`BLOK_TRACE_RUNS_PER_SECOND=all`, as when a pass comes each second and the budget leaves none out.

| 1,000 reads | Rows written | Database grew | p50 | p95 |
|---|---|---|---|---|
| A node that declares `network`, so each pass is journaled | 7,000 | 2.2 MB | 2.2 ms | 6.1 ms |
| Only reads | 3,000 | 1.1 MB | 0.6 ms | 5.8 ms |
| Only reads, `continuous` | 0 (one pass a minute) | under a page | 0.3 ms | 0.8 ms |

| 100 requests of 57 KB through three steps | Rows written | Database grew | p50 |
|---|---|---|---|
| As before | 1,200 | 35.6 MB | 84 ms |
| `neverStore` | 1,100 | 0.36 MB | 87 ms |

## What it does not cover

- What the app writes itself: its tables, `ctx.kv`, `realtime/publish@1`, a queue, a file, and the labels of `ctx.metrics`.
- What a handler prints to stderr outside a call, and what a proxy in front of the app logs.
- The SHA-256 of a request sent with an `Idempotency-Key`: whoever has the database can test a guess against it.
- What a person types to try a workflow in a Studio that runs apart from the app (`blokctl studio serve`): it waits in `blok_studio_asks` until the app takes it.
- A replica of an older BLOK does not know the options. Publish the new version first, and turn them on with the next one.
- Rows from before: a run opened without the setting keeps what it stored, until retention.
- A database's own files: SQLite's WAL and Postgres's never get the value, but neither feature erases older ones.

## Rejected

- **Sealing the values with a key thrown away at the end.** The bytes stay, and a copy of the database with the key reads them.
- **Storing the values and deleting them at the end.** They are in the WAL, in backups, and in the rows of every run a crash cut short.
- **Marking values rather than steps** (following a value through the run). A handler in any of thirteen languages can return part of it.
- **Making steps that read a marked step marked too, silently.** `save` returns an id the resumed run needs. `check` says it instead.
- **A setting of the whole project.** Someone reading a workflow must see that a crash does not resume it.
