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
- an `if`, `each`, `until`, or a call of a workflow, that reads what a step with `neverStore` **and effects** returned: it does not run again, so a run
  cut short before it decided could not decide any more. One that only reads runs again and may be read there: see the next section;
- a `wait` or an `undo` that reads any step with `neverStore`: both must act on what the run read the first time;
- a tag, or the result of an `idempotent` tool, that reads a step with `neverStore`.

`run/start@1` refuses such a workflow with `invalid_input`: a worker would start it from a stored row. A child whose answer was not stored
fails the step that waits for it with `child_failed`. Both are errors the node always declared: a new one would stop every app whose route maps its errors.

**Warned by `check`**, rule `stored-copy` (`"verifyAllow"` accepts it): a step without `neverStore` that reads a step with it, so what it returns may
be a copy; a workflow without it that gives a workflow with it what its own request holds, since the caller stores that request; and a step that hands what it reads to a table BLOK keeps (`queue/enqueue@1`, `stream/append@1`, `run/start@1`, `run/signal@1`).
Rule `not-resumed`: a workflow with `neverStore` and two or more steps with effects, which a crash can leave half done.

### A run that goes on goes the way it had gone

A step that only reads runs again on every new try, not only after a crash, and by then the run itself may have changed what it reads. An
order read as `pending`, marked `sent`, whose mail then failed for a passing reason: decided anew, `${order.status} == 'pending'` is false, the
block is passed by, and the run ends `completed` with no mail sent. A list read again is shorter, and an item's place goes to another.

So a run that may go on and holds a step with `neverStore` stores what it decides, in `blok_run_steps`:

| Where | Row | What it holds |
|---|---|---|
| `if` of a step, of a `fail`, of each branch of `conditions` | `<key>~if` | true or false |
| `until`, after each item | `<step>[i]~until` | true or false |
| `each` | `<step>~each` | for each item, 16 hex characters: a SHA-256 of the run's id and the item |

They land with the run's next durable write, and always before a step with effects starts. In a `transaction` block they commit with it. A new try
follows them and reads nothing for them. Each item of an `each` goes back to its place by its digest, whatever the order or the length of the new
list. An item that is not there any more needs nothing when its step had ended; when it had not, the run fails with `output_not_kept` and undoes what
came before. It never passes it by nor takes another for it. So give an `each` a list of ids, not of rows with a state in them.

What is not frozen is the content: a step that had not ended is given what is read then. A run without `neverStore` stores its reads, as ever, and none of these rows.

### `"continuous": true`, on a workflow

For a route read over and over, or a cron that mostly finds nothing.

- **Refused when the project loads** if its runs would be journaled: it may read, compute, ask outside (`http.read`, `network.read`)
  and make one commit on the project database. The message names the step that breaks it. The triggers above and `idempotency` are refused too.
- A pass that changed nothing, and one that failed as an earlier one did, is kept in the history **once a minute** for each workflow and error
  code, slow ones included and whatever `BLOK_TRACE_RUNS_PER_SECOND` says. One that changed something is kept under the usual budget.
- Every pass is still counted: `/metrics`, `blok_run_durations` and the left-out counters (a row for ten minutes, not one for each pass).
- A `GET` or `HEAD` that the workflow itself writes on `http/request@1` counts as asking. One whose method is a template does not.
- **Reading this machine** (which servers run, how busy it is) is declared `local.read`: any effect that ends in `.read` says that the node only looks. `local.exec`, or
  any other name, is refused. BLOK cannot see what a program a handler starts does, so the name in the contract is the only thing it can go by, as for
  `network.read`; taking `local.exec` for a read would make it so for every node that runs anything. A node that both looks and acts is two nodes.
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
- **Going back to an older BLOK.** It ignores the options in the plan of a run that is still open: it would take the marker for the request, or for what a step returned, and
  run the rest with empty values, and it would decide again what this one had decided. Before going back, take the options out of the workflows, publish that, and let the
  runs that began with them end: `SELECT run_id, workflow_id, status FROM blok_runs WHERE status IN ('running', 'waiting', 'queued', 'unwinding')` must list none of them. Stop with
  `blokctl cancel` the ones that would not end.
- The digests of an `each`: whoever has the database can test a guess of an item against one.
- Rows from before: a run opened without the setting keeps what it stored, until retention.
- A database's own files: SQLite's WAL and Postgres's never get the value, but neither feature erases older ones.

## Rejected

- **Sealing the values with a key thrown away at the end.** The bytes stay, and a copy of the database with the key reads them.
- **Storing the values and deleting them at the end.** They are in the WAL, in backups, and in the rows of every run a crash cut short.
- **Marking values rather than steps** (following a value through the run). A handler in any of thirteen languages can return part of it.
- **Making steps that read a marked step marked too, silently.** `save` returns an id the resumed run needs. `check` says it instead.
- **A setting of the whole project.** Someone reading a workflow must see that a crash does not resume it.
