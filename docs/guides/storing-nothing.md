# Content BLOK must not store, and reads that never stop

A run that changes something is journaled: its request, what each step returned and its answer are in the database, so a crash
never loses it nor does it twice. Two kinds of workflow want less:

- **It carries content nobody may keep**: an attachment, a message, a customer's document. Write `"neverStore": true`.
- **It runs over and over and mostly finds nothing**: a screen that polls, a cron of every few seconds. Write `"continuous": true`.

Without them, everything is stored as before.

The recommended ways are `neverStore` on the **whole workflow** and `continuous`. `neverStore` on a **step** is experimental: its rules may still change. What a crash does to a run in each:

- **`neverStore` on the workflow**: the run is not resumed and ends `failed` with `input_not_kept`; what its finished steps did stays done.
- **`continuous`**: nothing is resumed, as nothing was kept; the next request or the next tick is a new pass.
- **`neverStore` on a step** (experimental): the run goes on, and fails with `output_not_kept` when a step still needs a value that is gone or that changed.

## Store no value of a workflow

This route takes a text, writes its size and gives the text back:

```bash guide-test
blokctl init notes --runtimes runtime.nodejs
cd notes
blokctl migrate new sizes
```

```sql file=migrations/0001_sizes.sql
CREATE TABLE sizes (id TEXT PRIMARY KEY, bytes BIGINT NOT NULL);
```

```sql file=queries/add-size.sql
INSERT INTO sizes (id, bytes) VALUES (:id, :bytes)
```

```json file=workflows/v1/notes/take/take.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "notes/take",
  "description": "Takes a note and keeps only its size.",
  "version": "1.0.0",
  "trigger": { "http": {
    "method": "POST",
    "path": "/notes/:id",
    "idempotency": {},
    "body": {
      "type": "object",
      "required": ["text", "bytes"],
      "properties": { "text": { "type": "string" }, "bytes": { "type": "integer" } }
    }
  } },
  "neverStore": true,
  "steps": [
    { "name": "size", "node": "db/write@1", "inputs": {
      "query": "add-size", "params": { "id": "${request.params.id}", "bytes": "${request.body.bytes}" }
    } }
  ],
  "result": { "said": "${request.body.text}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 &
curl -sf --retry 60 --retry-delay 1 --retry-all-errors http://localhost:3000/health >/dev/null

# Whoever asks gets the whole answer.
curl -sf -X POST http://localhost:3000/notes/n1 -H 'idempotency-key: k1' \
  -H 'content-type: application/json' -d '{ "text": "a private note", "bytes": 14 }' | grep "a private note"

# The database has the run, and not the note.
sleep 2
test "$(cat .blok/dev.sqlite* | grep -ac 'a private note')" = 0
```

BLOK keeps that the run happened, when, how long each step took, how many bytes went in and out, and the code of an error. It does not keep:

- the request (address, query, headers and body), the answer, and what each step returned;
- the text and the details of an error. The caller still gets them;
- what the nodes log with `ctx.log` or `console.log`: a line keeps its level, its step and its size;
- the values Studio shows of a run, even with `"keepValues": "all"`.

It covers the workflows it calls as steps too.

## What you give up

**A run a crash cuts short is not resumed.** Nobody has its request any more. A worker ends it as `failed`, with `input_not_kept`. What its
finished steps did stays done, and no step with effects ever runs twice.

- **An error that would pass is not tried later.** The caller gets it at once, and asks again. A node's own `retries` still work inside the step.
- **An `Idempotency-Key` still stops a second run**, but BLOK no longer has the first answer. A repeat gets 409:

```bash guide-test
curl -s -X POST http://localhost:3000/notes/n1 -H 'idempotency-key: k1' \
  -H 'content-type: application/json' -d '{ "text": "a private note", "bytes": 14 }' | grep '"answer_not_stored"'
```

  Its body has the `status` the first one had, so a client knows whether it worked.
- **Running it again** (`blokctl rerun`, Studio) is refused with `input_not_kept`.
- **`blokctl check` refuses what needs a run that goes on later**: `wait`, `undo`, an approval, a `run/start@1` that waits.
- **It also refuses what starts from something stored**: a `queue`, `stream`, `runs` or `release` trigger, an `idempotent` tool, and
  `run/start@1` of this workflow. A queue and its dead letters hold the body of each job: queue an id, and read the content in a step.
- **Its `tags` read only `auth` and `env`**, because a tag is stored in clear.

It warns (`not-resumed`) when a run may leave more than one thing behind, one after the other: a crash between them leaves it half done.
Put them in one `transaction` block when they are writes to the database.

## Store no value of some steps

**Experimental.** Prefer `neverStore` on the whole workflow when a run need not survive a crash.

When it must, send it a reference and mark the steps that touch the content:

```json
{
  "trigger": { "http": { "method": "POST", "path": "/attachments/:id/send" } },
  "steps": [
    { "name": "file", "node": "attachments/read@1", "neverStore": true, "inputs": { "id": "${request.params.id}" } },
    { "name": "sent", "node": "mail/send@1", "neverStore": true, "inputs": { "attachment": "${file.content}" } },
    { "name": "noted", "node": "db/write@1", "inputs": { "query": "note-sent", "params": { "id": "${request.params.id}" } } }
  ],
  "result": { "ok": true }
}
```

After a crash the run goes on:

| The step | What happens |
|---|---|
| Only reads (`db.read`, `kv.read`, `http.read`, `network.read`, a `GET` of `http/request@1`), or computes | It runs again. What it returns counts only when it is the same as before. |
| Has effects, and had ended | It does not run again, and what it returned is gone. |
| Needs something that is gone, and had not ended | The run fails with `output_not_kept`, whether the step has effects or not, and the steps before it are undone. |

**A read that changed counts as gone.** The run's own steps may have changed what is read again: an order that was `pending` is now `sent`. BLOK keeps a digest of what each marked step
read, and compares. The same: the run goes on. Another: what it had done and decided stands, and the value is gone.

**One rule says the rest: a step, or a `wait`, that has not ended and needs a value that is gone fails with `output_not_kept`, and that ends the run.** A check with no effects (`validate/schema@1`, `jwt/verify@1`, one of your own)
is no exception: passed by, it would let through what it is there to stop. The run never goes the other way in silence, and no `catch` takes `output_not_kept`, on the step, on an item of a list, on the step that calls a workflow or on `run/start@1`: the run would go on
without what it left out. The text of an error of a marked step is gone too on a later try: after a `catch`, decide by `${no.code}` and not by `${no.message}`. `blokctl check` refuses a `catch` that names it.

Cancelling the run, or its `timeout`, still undoes what it did. A read that fails is tried again before it counts as gone. A run that failed is not resumed by hand; `blokctl rerun` starts a new one.

**A new run does it all again**, what the failed one had already done outside included. `blokctl rerun <run id> --dry-run` lists those steps and creates nothing; without it, the list
is printed before the run is created. Look at it first when a step sends or charges.

When an `undo` itself needs a value that is gone, which `blokctl check` refuses but a run that began before may have, the run ends `stuck`, and its error says `not undone:` with the name of each such step. Undo those by hand, then abandon the run
(`POST /__blok/api/runs/:id/abandon`, or Studio). Do not run it again: that would do them once more.

In an `undo`, `${error.message}` may read `The text of this error is not stored ("neverStore").` after a crash, when the run failed at a marked step. It is there to tell of the failure; decide by `${error.code}`, which stays.

The cost is that a run refuses to go on more often than it strictly has to. It goes on more often when:

- the marked step returns only what the run needs, and nothing that changes by itself, such as a time;
- what the run decides by, such as a state or a list of ids, comes from a step of its own. Leave `neverStore` out of that one when it is not private: it is then read once.

Do not mark a step when the run changes what it reads and still needs it afterwards, or when it returns something else each time: a passing error would then end the run half way instead of finishing it later.

Set `BLOK_JOURNAL_KEY` or `BLOK_SECRETS_KEY` in production (`BLOK_JWT_SECRET` will do): it is part of the key of those digests, so the database alone does not let anyone test a guess. They are erased when the run ends, though
the files of the database and its backups may keep them for a while: without one of those secrets, whoever has those files can test guesses.

`blokctl check` refuses:

- an `if`, `each`, `until`, or a call of another workflow, that reads what a marked step **with effects** returned: it does not run again, so nothing could be decided by it;
- a `wait` or an `undo` that reads any marked step: they need what was read the first time. One in a workflow it calls, too, when it reads that value from its `${request.body}`. Nor may they read the text or the details of an error a `catch` took from a marked step (`${no.message}`); `${no.code}` and `${no} != null` are fine;
- any of these in a workflow that a marked step calls, however deep: its steps store nothing either;
- a `catch`, or `idempotency.retryOn`, that names `output_not_kept`.

It warns (`stored-copy`) where a copy may still be stored:

- a step without `neverStore` that reads a marked one: mark it too;
- a marked step that reads the request's body or headers, which the run stores: mark the workflow. When it only takes an id from there, accept the warning in blok.json with
  `"verifyAllow": { "workflows/attachments/send@1": ["stored-copy"] }`;
- a workflow without `neverStore` that gives its request's body to a workflow with it: the caller stores the request;
- content given to a queue, a stream, a signal or a child run.

When the `result` reads a marked step, the answer is not stored either.

## Reads that never stop

```json file=workflows/v1/notes/count/count.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "notes/count",
  "description": "How many notes there are, for a screen that asks each second.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/notes" } },
  "continuous": true,
  "steps": [{ "name": "count", "node": "db/query@1", "inputs": { "query": "count-notes" } }],
  "result": { "notes": "${count.rows.0.n}" }
}
```

```sql file=queries/count-notes.sql
SELECT COUNT(*) AS n FROM sizes
```

```bash guide-test
blokctl check
curl -sf --retry 20 --retry-delay 1 --retry-all-errors http://localhost:3000/notes | grep '"notes":1'
```

- **No pass is journaled.** `blokctl check` refuses `continuous` on a workflow that would be, and names the step: it may read, compute, ask outside, and make one
  commit on the project database as the last thing it does. If a node only asks an outside service, declare `"effects": ["network.read"]` or `["http.read"]`, not `network`.
  One that looks at this machine and changes nothing (which processes run, which ports are open) declares `["local.read"]`. A `GET` of `http/request@1` is taken as it is.
- **The history has one row a minute**, not one for each pass: of the passes that changed nothing, slow ones too, and of the ones that fail with the same error. A pass that changed something is kept as
  any other run.
- **Every pass is counted**: `/metrics` and the workflow's page in Studio say how many there were and how long they took.
- **An error that would pass is not made into a durable run.** The caller gets it, and a cron tries at its next time.

A cron can take both: it reads private content every few seconds, and stores neither the content nor the pass.

To hear of news instead of asking for it, look at [live routes](live-routes.md) and [channel triggers](channel-triggers.md).

## What neither covers

- **What your app writes itself**: its tables, `ctx.kv`, a file, a queue, the labels of `ctx.metrics`.
- **What is outside BLOK**: the log of a proxy in front of the app, and what a program that a handler starts prints.
- **The `Idempotency-Key` itself and a SHA-256 of its request**, which are kept to recognise a repeat. Someone with the database can test a guess of a short text against it.
- **An older version of BLOK**, which does not know these options. While you publish, both versions run: update BLOK first, and turn them on with the next deploy.
- **Going back to an older version of BLOK** while runs with these options are open: it does not know them. Take the options out, publish, let those runs end, and then go back.
- **Rows from before.** They go with retention, 30 days after their run ended. Runs that were open keep the version they started with.

The reasons are in [ADR 0083](../architecture/adr-0083-runs-that-store-no-values.md).
