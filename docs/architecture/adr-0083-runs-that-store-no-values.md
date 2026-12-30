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

On a workflow it is the recommended way. On a step it is experimental: its rules may still change.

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
| The process dies | the run resumes. A step that only reads runs again, and what it returned counts only if it is the same; one with effects never runs again | the run is not resumed. A worker ends it `failed` with `input_not_kept` once its lease is over (30 s) |
| A step that has not ended needs an output that is gone, or that changed | the run fails with `output_not_kept`, whether the step has effects or not, and what came before is undone | (not resumed) |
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
  cut short before it decided could not decide any more. One that only reads may be read there: see the next section;
- in a workflow that a step with `neverStore` calls, however many calls deep, the same as if each of its steps had it: none of them stores anything either;
- a `wait` or an `undo` that reads any step with `neverStore`: both must act on what the run read the first time. So does one in a called workflow that reads, from its
  `${request.body}`, a field its caller filled from such a step, however many calls deep, and one that reads the text or the details of an error a `catch` took from such a step (its code, and `!= null`, may be read);
- a `catch` or an `idempotency.retryOn` that names `output_not_kept`;
- a tag, or the result of an `idempotent` tool, that reads a step with `neverStore`; a tag that reads the text of its error.

`run/start@1` refuses such a workflow with `invalid_input`: a worker would start it from a stored row. A child whose answer was not stored,
or that ended with `output_not_kept`, fails the step that waits for it with `output_not_kept`. That is an error of the host, as `timeout` is, and not one the node declares: a new one in its contract would stop every app whose
route maps its errors.

**Warned by `check`**, rule `stored-copy` (`"verifyAllow"` accepts it): a step without `neverStore` that reads a step with it, so what it returns may
be a copy; a workflow without it that gives a workflow with it what its own request holds, since the caller stores that request; and a step that hands what it reads to a table BLOK keeps (`queue/enqueue@1`, `stream/append@1`, `run/start@1`, `run/signal@1`).
Rule `not-resumed`: a workflow with `neverStore` and two or more steps with effects, which a crash can leave half done.

### A read that changed is a read that was lost

A step that only reads runs again on every new try, not only after a crash, and by then the run itself may have changed what it reads. An
order read as `pending`, marked `sent`, whose next step failed for a passing reason: read again it is `sent`, `${order.status} == 'pending'` is false, and the run
would end `completed` with no mail sent. A list read again is shorter. One rule covers all of it:

> A step that has not ended and needs a value that is gone fails with `output_not_kept`, whether it has effects or not, and that error ends the run: nobody takes it as data.

Only two things are outside it: a run that undoes, which goes past what it had read to every step it has to undo, and a step that reads anew and had ended before, whose output is then gone as well.

- The run keeps a **digest** of what each such step returned (`<step>~read` in `blok_run_steps`). It is stored before any step with effects starts.
- On a new try the step runs again. **The same digest**: the value is the one it was, so whatever comes next is what would have come. **Another one**: the
  value is lost, just as the output of a step with effects is.
- When it fails to read again, the run is tried again as for any step (its `retries`, its node's, else five tries). Only then is the value lost. No `catch` takes that failure: the
  first time there was none.
- **A run that only undoes reads nothing again**: one that was cancelled, or whose time is over. The value counts as lost and the run goes past it to every step it had ended, so
  each `undo` runs. It ends as it would without `neverStore`.
- What the run had already done or decided stands. A step that ended is known by its row. An `if`, a branch, a `fail` and an `until` are known by `<key>~if` and
  `<step>[i]~until` (true or false), and an `each` by how many items it had (`<step>~each`).
- What would still **use** the lost value fails the run, and what came before is undone: a condition not decided yet, an item not done yet, the inputs of any step that has not ended, those of a
  called workflow included, and what a `wait` that is not over waits for (its event, its time, its timeout). `check` refuses such a wait; a run whose plan is from before it did ends there.
- **The text and the details of an error** of such a step are values too. Whoever goes on after a `catch` finds its code and node on a later try, and not its text: a step or a condition that needs
  `${no.message}` then fails the same way. `${no} != null` and `${no.code}` hold.

So a run ends as it would have ended without `neverStore`, or says that it cannot.

**The cost: it refuses more often than it must.** A read whose clock moved is another read, and a step that only shapes a value for something nobody needs any more ends the run too. Have the
marked step return only what the run needs, and nothing that changes by itself; put what the run decides by (a state, a list of ids) in a step of its own, without `neverStore` when it is not private.

**When not to use it on a step:** when the run changes what the step reads and needs it afterwards, or when the step returns something else each time. There a passing error or a crash ends the run half way
instead of finishing it later. Store the value, read it again by a reference in a step after the change, or do the reading and the acting in one step.

**Nobody takes `output_not_kept` as data.** A run that went on after it would end `completed` with something left out, which is what this section forbids. So it is not taken by the `catch` of a step, with
a list of codes or without; by one with `items`, for one item; by the step that calls the workflow, or the `run/start@1` that waits for it. The `onError` of a step runs and may tell of it, and a
`fail` in it does not give it another code. Beside other branches, it is the error their parent reports. A step whose inputs cannot even be built from what is gone (`${found.rows.0.id}`) fails with it too, and so does a `fail` whose
message reads it. A job of a queue goes to the dead letters, as with any error that is not retried. A node of the app that declares a code of the same name keeps its own.

**An `undo` that lacks the value.** `check` refuses an `undo` that reads a step with `neverStore`, or one of a workflow that such a step calls. Nor may it read the text of an error a `catch` took from
one. A run whose plan is from before may have such an `undo`: it fails, the others run, and the run is `stuck` with `not undone: "<step>"` in its error, which then does not say to run it again.
`${error.message}` in an `undo` is the one text that is not refused: after a crash it may say that it is not stored, so that an `undo` never fails for want of the reason it runs for. `${error.code}` stays.

A run that failed cannot be resumed by hand: `run_not_resumable` says to run it again as a new one. The error `output_not_kept` says that the value changed, could not be read
again (with the code and the node of that failure, not its text), or came from a step that does not run twice. It says that `blokctl rerun` repeats what was done outside; never the value. `blokctl rerun` prints the steps that act again before
it creates the run.

Three tests draw or list workflows, each with a passing error and with the process killed. All have gates among their steps: steps with no effect that refuse what they are given.

- `never_store_orders.rs` runs every order of up to five steps out of a read, an effect that changes what is read (alone, and in a `transaction`), a step that fails once, a condition, an `each`, a
  step that sends what was read and a gate, against the same workflow without the option. The shorter ones run also with a `catch` on every step, on the step of a workflow that calls them, with
  codes and without, and with an `onError` that renames the failure. Of 6,568 runs, 6,152 did and ended the same, 416 refused, and none did anything else.
- `never_store_stops.rs` stops a run after an error, after its process died, and at a wait, in every order of up to five steps with an `undo`: cancelled with its undos and without, or out of time, the
  undos working, failing, or dying half way. All 18,936 ended as without the option.
- `never_store_parallel.rs` draws workflows with branches side by side, conditions, lists, blocks, called workflows (some by a step with `neverStore`), waits for what was read and undos, the gates with a `catch`, an `onError` or neither, and holds each run
  against what the workflow says for one value of each read. Of 12,000 runs with the option, 1,519 refused and none was wrong.

With gates passed by, as under "Rejected", the first finds 68 wrong runs and the last 130 of as many. With waits that do not ask whether they have their value, the last finds 709.

**The digest tells nothing to who has the database.** It is an HMAC-SHA256 under a random key of the run joined with a secret of the installation: `BLOK_JOURNAL_KEY`, else
`BLOK_SECRETS_KEY`, else `BLOK_JWT_SECRET`, which every replica shares and the database never holds. When the run ends, its key and its digests are erased. A run that a queue may
start again after it failed keeps them, as it keeps its steps (ADR 0030). With none of the three set, the run's own key is all there is, and it lies beside the digests: someone with the database can test a guess while the run is
open, and `serve` says so once (`journal_unsealed`).

Erased is not gone from the disk. SQLite keeps the old rows in its WAL until a checkpoint and in freed pages until they are written over or a `VACUUM`; Postgres keeps them in its WAL, in dead rows until
`VACUUM`, and in every backup. Without a secret, whoever has those files can find the key and the digests of a run that ended and test guesses, so a short text or one of a few values can be told. It
does not give them the value itself. With a secret they can test nothing. Set one. Changing the secret while a run is open makes its reads look changed: it fails, it does not go wrong.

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
- Rows from before: a run opened without the setting keeps what it stored, until retention.
- A database's own files: SQLite's WAL and Postgres's never get the value, but neither feature erases older ones.

## Rejected

- **Sealing the values with a key thrown away at the end.** The bytes stay, and a copy of the database with the key reads them.
- **Storing the values and deleting them at the end.** They are in the WAL, in backups, and in the rows of every run a crash cut short.
- **Marking values rather than steps** (following a value through the run). A handler in any of thirteen languages can return part of it.
- **Making steps that read a marked step marked too, silently.** `save` returns an id the resumed run needs. `check` says it instead.
- **Letting a step with no effects pass the loss on**, so that only what acts on it fails. Such a step may be there to refuse (a check of the app's, `validate/schema@1`, `jwt/verify@1`,
  `webhook/verify@1`), with nothing that reads its output: passed by, what it would have barred was done and the run ended `completed`. The host cannot tell it from a step that shapes a value.
- **A setting of the whole project.** Someone reading a workflow must see that a crash does not resume it.
