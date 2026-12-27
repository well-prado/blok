# Concepts

## Node

A node is one operation with a fixed interface: `orders/create@1`. It is a folder,
`nodes/v1/<name>/`, holding:

- **`<name>.contract.json`**, the [contract](#contract);
- **the handler**, in one of 13 languages (`.mjs`/`.ts`, `.py`, `.go`, `.rs`, `.rb`, `.php`,
  `.ex`, `.java`, `.kt`, `.cs`, `.swift`, `.dart`): `execute(input, ctx)` returns the output or
  throws a declared error;
- **`<name>.test.json`**, its cases, run by `blokctl test` in the node's own language on a fresh
  database.

Handlers run in persistent workers, a small pool per language, never a process per call
([ADR 0019](architecture/adr-0019-polyglot-local-workers.md)). The `@1` is the contract's major
version: a breaking change is a new `@2` beside it.

BLOK ships built-in nodes (database, HTTP, queue, templates, crypto, money, ...) and official
**blocks** (`@blok/auth`, `@blok/billing`, ...) whose nodes and workflows are ejected into your app
as code you own.

## Contract

The contract is what the rest of the app may rely on, and what `blokctl check` checks every
workflow against:

```json
{
  "id": "orders/create@1",
  "input":  { "type": "object", "properties": { "sku": { "type": "string" } }, "required": ["sku"] },
  "output": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false },
  "errors": ["out_of_stock"],
  "effects": ["db"],
  "connections": { "psp": { "provider": "stripe" } }
}
```

- **Closed output**: `"additionalProperties": false`, so a later step can only read fields that exist.
- **Errors**: every business error the handler may throw; a route maps each to an HTTP status.
  Errors that mean nothing was done (an outage, a rate limit) go in `"retryable"` too. A node that sends only on
  its first start (`ctx.stepStarts` 1) also lists in `"nothingDone"` those that mean the call never acted, so
  that a refused start is not counted and the retry sends. A retryable error may say how long the service
  asked to wait (`err.retryAfterMs`, a 429's `Retry-After`): the run tries again only after it.
  A step that fails rolls back what it wrote; errors after which the write must stay (a
  counted login try) go in `"keepsWrites"`.
- **Connections**: secrets reach a handler as `ctx.connections.<handle>`, bound with
  `blokctl connection add`, never from the environment.
- **Properties** and **proofs**: claims checked on generated inputs (`blokctl test --properties`,
  [ADR 0040](architecture/adr-0040-node-properties.md)) or proved in Lean
  ([ADR 0043](architecture/adr-0043-proved-nodes.md)).

The [contract schema](reference/schemas.md) lists every field.

## Effects

`"effects"` says what a node changes outside its output: `db` (the project database through
`ctx.sql`), `db.read` (reads it only), `http`, `mail`, `payment`, ... An empty list means a pure
node. Effects decide:

- whether a step may sit in a `transaction` block (only `db` and `db.read`);
- whether a run is **durable** (journaled and resumed): any effect other than `db.read`, a `wait`
  or an `undo` makes it so;
- what the workflow verifier warns about (an effect followed by a step that can fail, with no
  `undo`; [ADR 0041](architecture/adr-0041-workflow-verification.md)).

Declare them honestly: they are how BLOK knows what is safe to retry.

## Workflow

A workflow is a JSON file, `workflows/v1/<name>/<name>.json`, with a trigger, steps and a result:

```json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "create-order",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/orders", "auth": { "mode": "required" }, "errors": { "out_of_stock": 409 } } },
  "steps": [
    { "name": "order", "node": "orders/create@1", "inputs": { "sku": "${request.body.sku}", "customer": "${auth.subject}" } }
  ],
  "result": { "id": "${order.id}" }
}
```

`${...}` reads the request (`request.body`, `request.query`, `request.params`, `request.headers`),
the caller (`auth.subject`) and earlier steps (`order.id`). Besides steps there are blocks:
`conditions` (if/else), `parallel`, `transaction` (one database transaction), `wait` (for a signal
or a time), `fail` (end with a declared error), and per step `if`, `each`, `onError` and `undo`. A
step may also call another workflow (`"node": "workflows/billing/charge@1"`). `blokctl check` types
every `${}` against the contracts, so a misspelt field fails before anything runs. Workflows can
also be written as TypeScript or Rust code ([ADR 0023](architecture/adr-0023-workflows-as-code.md)).

## Trigger

What starts a run:

| Trigger | Starts a run on |
| --- | --- |
| `http` | A request: `method`, `path`, `auth`, `query`/`body` schemas, `errors`, `idempotency`, `rateLimit` |
| `cron` | A schedule (`"0 3 * * *"`, with `timezone`) |
| `queue` | A job queued by `queue/enqueue@1` (`concurrency`) |
| `stream` | A record of a stream, in order per partition: from `stream/append@1`, or from a broker through `source` (RabbitMQ, Kafka, MQTT) |
| `channel` | A notice on a realtime channel (`realtime/publish@1`): one background run that takes all that is ready |
| `release` | A published version: one background run for each, whatever the number of replicas ([guide](guides/releases.md)) |
| `runs` | Runs of other workflows that failed for good, got stuck or missed a deadline: one background run that tells somebody ([guide](guides/failed-runs.md)) |
| `mcp` | An agent's tool call on `POST /mcp` |

A workflow without a trigger runs only as a step of another or with `blokctl run`. The
[workflow schema](reference/schemas.md) lists every option.

## Run, journal and durable runs

Each trigger event is a **run**. A run whose workflow has an effect (other than `db.read`), a
`wait` or an `undo` is **durable**: every step's start and result is written to the **journal** in
the project database before the run moves on. If the process dies, another one (`serve --workers`)
picks the run up and replays it from the journal: finished steps are not run again, and a step
that was in flight starts again with the same `ctx.stepKey`, so a handler passes that key to the
outside service as an idempotency key (and checks `ctx.stepStarts` when the service takes none).

A retryable error retries the run with backoff; a `wait` parks it until a signal or a time; a
failure for good runs the `undo` entries of the steps that finished. A durable run finishes on the
workflow version it started with ([ADR 0022](architecture/adr-0022-durable-runs-v2.md)). A run of
pure steps writes no journal: if it is lost, the caller simply calls again.

## The app

An app is a folder with `blok.json` ([reference](reference/blok-json.md)), `nodes/`, `workflows/`,
`migrations/`, `queries/` and `templates/`. `blokctl check` checks it all statically;
`blokctl dev` runs it with Studio; `blokctl serve` runs it in production on Postgres;
`blokctl cloud deploy` puts it on BLOK Cloud ([ADR 0039](architecture/adr-0039-what-is-a-blok-app.md)).
