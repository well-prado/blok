# A modular project

A BLOK app is modular when someone who has never seen it can find where a thing happens, change it
in one place, and replace a part without reading the rest. This guide has the rules our example
projects follow, the commands that check them, and the script every comparison with an original
project uses.

Three layers hold the app, and each has one job:

| Layer | What goes there | What never does |
|---|---|---|
| Workflow | Who may call, in what order things happen, what is answered | Code, SQL |
| Node | One operation, with a closed contract, that knows nothing about who calls it | Routes, other Nodes |
| Query and migration | What is read and written, and the rules the data itself keeps | Decisions about the caller's screen |

## The rules

### Workflows

1. **One workflow is one behaviour.** The same behaviour on another route is an entry in the
   trigger's `aliases`, never a copied file.
2. **Named by resource and verb.** `orders/create`, `orders/list`, `order-items/remove`. The `name`
   field is the file's path. No numbers, no abbreviations, no names of the project it was ported from.
3. **Described in one sentence:** what it does for the caller, and anything they would not expect.
4. **Every write declares its `body`.** A shape used by two workflows lives once in `schemas/`.
5. **A route never pretends.** When something is not implemented, it answers an error that says so.
   It does not answer `queued` and queue nothing.
6. **A flow repeated in several workflows is a workflow of its own**, called as a step.
7. **What depends on a condition is made under one name.** When every branch of a `conditions` block
   with an `else` makes the step `customer`, what comes after reads `${customer.id}` once.

#### Keeping the shape of another server's API

A port often has to answer what the original answers. A name with other characters than letters,
digits, `-` and `_` goes in brackets, `${request.query['page[size]']}`, and the trigger's `query`
schema types it like any other. `$http` in `result` says the whole answer: no body,

```json
"result": { "$http": { "status": 204 } }
```

or a text (`rawBase64` instead of `rawText` for bytes, `body` for JSON):

```json
"result": { "$http": { "rawText": "run ${run.id}\n", "headers": { "Content-Type": "text/plain; charset=utf-8" } } }
```

For JSON with a header or a cookie, use `"response"` next to `result` instead.

#### Keeping the requests that were refused

A body its schema refuses never reaches the workflow, so the workflow cannot write it down. An app that shows every
request it was sent, the refused ones too, names a workflow for them:

```json
"trigger": { "http": { "method": "POST", "path": "/v1/events", "body": { "$ref": "event" },
  "refused": { "run": "workflows/requests/refused@1" } } }
```

It runs with the same request (`params`, `query`, `headers`, and `${auth}` when the caller had signed in, null
otherwise) and `${request.body}` = `{ status, code, answer, body }`: what the caller gets, and the body as it was sent.
It hears of every 4xx BLOK gave before the workflow ran, but for a rate limit's, or a flood would write a row per
request. The caller's answer never changes, and goes out once that run ended, so keep it to one write.
Nobody checked what is in it: store it as text or JSON, never act on it.

### Errors

An error stops, says what happened and leaves a way out. It never repeats without end.

- **Every retry has a limit.** A durable run and a queue have one by default. A `stream` trigger
  sets `maxAttempts`, and the record it gives up on goes to the stream `<name>.dead` with its error.
- **Only an error that can pass is retried.** An outage or a rate limit goes in the contract's
  `retryable`. A refusal (`invalid_input`, `forbidden`) does not: it will be refused again.
- **A screen never retries by itself without a count.** It tries once, then shows what happened and
  a button. A sign-in page renews a session only when `flash.session` is `expired`. When no page
  answers at all, the host's own notice does this for every page app: a read opens again once, after
  `/ready` answers, and a write is never sent again.
- **What gives up is kept somewhere a person looks:** the dead letters (`blokctl queue dead`), the
  dead stream (`blokctl stream tail <name>.dead`), or a `stuck` run in Studio.

BLOK enforces the last line itself: a run or job that kills its process at every attempt is undone
and ended with `run_never_ended`, and a page and a sign-in page that send the browser to each other
are stopped with `sign_in_loop`.

### Nodes

7. **Climb the reuse ladder first:** a built-in node, a `@blok/*` block, a catalog node, a node the
   project has. Only then write one, and say why in its contract's `reuse.why`.
8. **One operation per node.** A node with an `op` or `action` input is several nodes.
9. **Closed contract:** `additionalProperties: false` on the output, every business error in
   `errors`, honest `effects`, secrets only through `connections`.
10. **A test beside it**, with a case for each error and each effect; a node that moves money or
    changes state also declares `properties`.
11. **Shared code is a module** (`lib/<name>/module.json`) that the contract lists in `uses`.

### Data

12. **Fixed SQL goes in `queries/<resource>/<verb>.sql`** and runs with `db/query@1` or
    `db/write@1`, with a comment for what the statement does not show.
13. **Tables change only in migrations**, and an applied one is never edited.
14. **Reads declare `db.read`.** A read marked `db` counts as a write: beside a real write it makes each
    request a journaled run. A route whose only change is one `db` step, or one `transaction` block, runs
    without the journal by itself ([ADR 0059](../architecture/adr-0059-fast-runs-chosen-by-the-engine.md)).

### Access

15. **Who may use a route is a named rule**, in `blok.json` `access`, and the route picks it in
    `auth.access` ([ADR 0060](../architecture/adr-0060-access-rules-on-the-route.md)). The check is
    not a step copied into each workflow, and a route that names no rule does not load.
    A block's routes take the rule you name when you add it: `blokctl add block @blok/mail --db resend --access own`.

### How these map to SOLID

| Principle | Where BLOK puts it |
|---|---|
| Single responsibility | Rules 1 and 8: one behaviour per workflow, one operation per node |
| Open for extension, closed for change | A new major (`@2`) beside the old one; the old contract does not change |
| Substitution | Two nodes that declare the same `implements` can take each other's place |
| Small interfaces | Closed contracts: a node asks only for the fields it uses |
| Depend on abstractions | A step names a contract; `connections` and `providers` pick what is behind it |

## Check them

A machine checks most of the rules. These four run in the project's CI, and each fails the build:

```bash
blokctl check
blokctl doctor --workflows
blokctl doctor --reuse --min 60
blokctl test
```

`doctor --workflows` covers rules 1 to 4:

| Code | What it found |
|---|---|
| `copied_workflow` | Two workflows that differ only in route and name, with the same path parameters |
| `name_path` | A `name` that is not the file's path |
| `numbered_name` | A name that ends in a number |
| `no_description` | No description, or the one `blokctl new workflow` writes |
| `no_body_schema` | A write that reads `request.body` and declares no `body` |

`doctor --reuse --min 60` covers rules 7 and 8, and fails when fewer than 60 % of the steps run
built-in, block, connector or package nodes. Raise the number as the project improves, and never
lower it to make a change pass. The score counts steps, so a node of yours used in every route
weighs as much as it is used.

Rules 5 and 6 need a reader.

## Try it

Start an app with one workflow that two routes share:

```bash guide-test
blokctl init shop --runtimes runtime.nodejs && cd shop
rm -rf workflows/* nodes/*
```

```sql file=migrations/0001_orders.sql
CREATE TABLE orders (id TEXT PRIMARY KEY NOT NULL, item TEXT NOT NULL);
```

```sql file=queries/orders/create.sql
INSERT INTO orders (id, item) VALUES (:id, :item) RETURNING id, item
```

```json file=workflows/v1/create-order/create-order.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "create-order",
  "description": "Records an order for one item.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "aliases": [{ "path": "/v1/orders" }],
      "status": 201,
      "body": {
        "type": "object",
        "properties": { "item": { "type": "string", "minLength": 1 } },
        "required": ["item"],
        "additionalProperties": false
      },
      "errors": { "sql_constraint_failed": 409, "sql_expect_failed": 409, "random_unavailable": 503 }
    }
  },
  "steps": [
    { "name": "id", "node": "id/uuid@1", "inputs": { "prefix": "order_" } },
    {
      "name": "order",
      "node": "db/write@1",
      "inputs": { "query": "orders/create", "params": { "id": "${id.id}", "item": "${request.body.item}" }, "expect": 1 }
    }
  ],
  "result": "${order.rows.0}"
}
```

```bash guide-test
blokctl check
blokctl doctor --workflows
blokctl doctor --reuse --min 100
```

Now copy the workflow to answer one more route, the way a project usually grows, and the lint says
where the route belongs:

```bash guide-test
mkdir -p workflows/v1/create-order-2
sed 's#"/orders"#"/v2/orders"#; s#"/v1/orders"#"/v3/orders"#' workflows/v1/create-order/create-order.json \
  > workflows/v1/create-order-2/create-order-2.json
if blokctl doctor --workflows > lint.txt 2>&1; then echo "the copy was not found" && exit 1; fi
grep copied_workflow lint.txt && grep numbered_name lint.txt && grep name_path lint.txt
rm -r workflows/v1/create-order-2
```

Both routes run the same workflow, with one rate limit and one set of idempotency keys:

```bash guide-test
(blokctl dev --port 3000 > dev.log 2>&1 &)
for _ in $(seq 60); do curl -sf http://127.0.0.1:3000/health > /dev/null && break; sleep 0.5; done
curl -sf -X POST http://127.0.0.1:3000/orders -H 'content-type: application/json' -d '{"item":"tea"}' | jq -e '.item == "tea"'
curl -sf -X POST http://127.0.0.1:3000/v1/orders -H 'content-type: application/json' -d '{"item":"mate"}' | jq -e '.item == "mate"'
```

## Comparing a port with its original

Every example that rebuilds an existing project publishes the same page, filled in the same order,
so two examples can be read side by side.

1. **What is compared.** The original's version or commit, the port's, the BLOK version, the date,
   and the machine.
2. **Same work.** Which calls both sides answer, how the answers were compared, and the list of
   what the port does not do. Services the port has no use for are named, with what they weigh.
3. **Architecture, before and after.** Containers, languages, and where a request goes on each side.
4. **Code.** Lines of the backend on each side, without tests, generated files and front-end, and
   the command that counted them. The port also shows its workflows, custom nodes and reuse score.
5. **Memory.** At rest and at the peak under load, container by container.
6. **Speed.** Requests per second, p50, p95, p99 and failures, with the same clients and data.
7. **Tests.** How many, of what kind, and how long they take.
8. **One command** that repeats the measurement on the reader's machine.
9. **What this does not say.**

And the rules that keep it fair:

- **Tune the original as its makers advise.** Give its server one worker per CPU and also the
  2 × CPU + 1 of its documentation, not only the default, and show every run.
- One system up at a time, on the same machine, with the same database version and data.
- A number that favours the original is published like the others.
- Compare systems, not languages: the page says what each side was running, and claims nothing
  about the framework behind it.
- Use the original's name only to say what was ported. It is not an endorsement, and its license is
  kept.

[Plane on BLOK](../benchmarks/plane-ram.md) is the first one.

## See also

- [Workflow reference](../reference/workflow.md): `aliases`, `body`, sub-workflows
- [Contract reference](../reference/contract.md): `reuse`, `implements`, `properties`
- [The project database](database.md)
