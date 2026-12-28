# Testing an app

`blokctl test` runs everything: each node in its own language, and each route through the app's own router. Every file starts
from an empty database with your migrations applied, and gets only the connections it names, so a test never touches real data
or a real account.

| Question | Command | Written in |
|---|---|---|
| Does this node do what I expect? | `blokctl test` | `<name>.test.json` beside the contract |
| Does this route answer what I expect? | `blokctl test` | `<name>.test.json` beside the workflow |
| Is a rule true for every input? | `blokctl test --properties` | `"properties"` in the contract |
| What if the process dies halfway? | `blokctl test --faults <workflow>` | nothing: the engine makes the faults |
| Do the files fit together? | `blokctl check` | nothing: it reads the contracts |

This guide builds a payout: a fee is taken, the payout is written, and the bank is asked to pay.

```bash guide-test
blokctl init payouts --runtimes runtime.nodejs
cd payouts
mkdir -p migrations queries/payouts nodes/v1/{split,pay} workflows/v1/payouts/create
```

```sql file=migrations/0001_payouts.sql
CREATE TABLE payouts (id TEXT PRIMARY KEY, seller TEXT NOT NULL, net INTEGER NOT NULL, state TEXT NOT NULL);
```

```sql file=queries/payouts/add.sql
INSERT INTO payouts (id, seller, net, state) VALUES (:id, :seller, :net, 'asked')
```

```sql file=queries/payouts/refuse.sql
UPDATE payouts SET state = 'refused' WHERE id = :id
```

## A node

`fees/split@1` takes a fee, in hundredths of a percent, from an amount in cents:

```json file=nodes/v1/split/split.contract.json
{
  "id": "fees/split@1",
  "description": "Splits an amount into a fee and what is left.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["cents", "rate"],
    "properties": {
      "cents": { "type": "integer", "minimum": 1, "maximum": 100000000 },
      "rate": { "type": "integer", "minimum": 0 }
    }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["fee", "net"],
    "properties": { "fee": { "type": "integer" }, "net": { "type": "integer" } }
  },
  "errors": ["fee_too_high"],
  "effects": [],
  "properties": [
    { "name": "no cent is lost", "holds": "output.fee + output.net == input.cents" },
    { "name": "nobody owes money", "holds": "output.net >= 0" }
  ],
  "reuse": { "checked": ["money/apply-fee@1"], "why": "Shows a node under test; money/apply-fee@1 does this in a real app." }
}
```

```js file=nodes/v1/split/split.mjs
export default async function execute({ cents, rate }) {
  if (rate > 10000) {
    throw Object.assign(new Error("The fee is more than the amount."), { code: "fee_too_high" });
  }
  const fee = Math.round((cents * rate) / 10000);
  return { fee, net: cents - fee };
}
```

A case is an input and what to expect. Write one per declared error:

```json file=nodes/v1/split/split.test.json
{
  "generate": {
    "type": "object",
    "required": ["cents", "rate"],
    "properties": {
      "cents": { "type": "integer", "minimum": 1, "maximum": 100000000 },
      "rate": { "type": "integer", "minimum": 0, "maximum": 12000 }
    }
  },
  "cases": [
    { "name": "takes 2.5%", "input": { "cents": 1000, "rate": 250 }, "expect": { "output": { "fee": 25, "net": 975 } } },
    { "name": "refuses a fee above the amount", "input": { "cents": 1000, "rate": 10001 }, "expect": { "error": "fee_too_high" } }
  ]
}
```

The output is compared as a subset: keys you leave out are not looked at. Lists and values must be equal.

## A node that calls a service

`"http"` in the test file is a small fake service, and `{{http}}` is its address:

```json file=nodes/v1/pay/pay.contract.json
{
  "id": "bank/pay@1",
  "description": "Asks the bank to pay a seller.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["payout", "cents"],
    "properties": { "payout": { "type": "string" }, "cents": { "type": "integer", "minimum": 0 } }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["transfer"],
    "properties": { "transfer": { "type": "string" } }
  },
  "errors": ["provider_rejected", "upstream_unavailable"],
  "retryable": ["upstream_unavailable"],
  "effects": ["payment"],
  "connections": { "bank": { "provider": "bank" } },
  "properties": [{ "name": "names the transfer", "holds": "len(output.transfer) > 0" }],
  "reuse": { "checked": ["http/request@1"], "why": "Turns the bank's answers into our error codes." }
}
```

```js file=nodes/v1/pay/pay.mjs
export default async function execute({ payout, cents }, ctx) {
  const { baseUrl, apiKey } = ctx.connections.bank;
  const answer = await fetch(`${baseUrl}/transfers`, {
    method: "POST",
    headers: { authorization: `Bearer ${apiKey}`, "content-type": "application/json", "idempotency-key": ctx.stepKey ?? payout },
    body: JSON.stringify({ cents }),
  }).catch(() => null);
  if (!answer || answer.status >= 500) {
    throw Object.assign(new Error("The bank did not answer."), { code: "upstream_unavailable" });
  }
  if (!answer.ok) {
    throw Object.assign(new Error("The bank refused the transfer."), { code: "provider_rejected" });
  }
  return { transfer: (await answer.json()).id };
}
```

```json file=nodes/v1/pay/pay.test.json
{
  "connections": { "bank": { "baseUrl": "{{http}}", "apiKey": "made-up" } },
  "http": [
    { "method": "POST", "path": "/transfers", "status": 201, "body": { "id": "t1" } },
    { "method": "POST", "path": "/refuses/transfers", "status": 422, "body": {} },
    { "method": "POST", "path": "/away/transfers", "status": 503, "body": {} }
  ],
  "cases": [
    { "name": "pays", "input": { "payout": "p1", "cents": 975 }, "expect": { "output": { "transfer": "t1" } } },
    {
      "name": "is refused",
      "connections": { "bank": { "baseUrl": "{{http}}/refuses", "apiKey": "made-up" } },
      "input": { "payout": "p1", "cents": 975 },
      "expect": { "error": "provider_rejected" }
    },
    {
      "name": "gets no answer",
      "connections": { "bank": { "baseUrl": "{{http}}/away", "apiKey": "made-up" } },
      "input": { "payout": "p1", "cents": 975 },
      "expect": { "error": "upstream_unavailable" }
    }
  ]
}
```

A node that uses the database takes `"setup"` (rows to start from) and `"expect": { "sql": [..] }` (rows to find afterwards), as
the route below does. A node that reads the time takes `"now": "2026-01-01T00:00:00Z"`.

## A route

```json file=workflows/v1/payouts/create/create.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "payouts/create",
  "description": "Pays a seller what is left after the fee.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/payouts",
      "status": 201,
      "auth": { "mode": "required" },
      "idempotency": { "required": true },
      "rateLimit": { "limit": 10, "per": "1m" },
      "errors": { "fee_too_high": 422, "provider_rejected": 502, "upstream_unavailable": 503,
        "sql_constraint_failed": 409, "random_unavailable": 503 },
      "body": {
        "type": "object",
        "additionalProperties": false,
        "required": ["cents"],
        "properties": { "cents": { "type": "integer", "minimum": 1, "maximum": 100000000 } }
      }
    }
  },
  "steps": [
    { "name": "split", "node": "fees/split@1", "inputs": { "cents": "${request.body.cents}", "rate": 250 } },
    { "name": "id", "node": "id/uuid@1", "inputs": {} },
    {
      "name": "asked",
      "node": "db/write@1",
      "inputs": { "query": "payouts/add", "params": { "id": "${id.id}", "seller": "${auth.subject}", "net": "${split.net}" } },
      "undo": [
        { "name": "refused", "node": "db/write@1", "inputs": { "query": "payouts/refuse", "params": { "id": "${id.id}" } } }
      ]
    },
    { "name": "paid", "node": "bank/pay@1", "connect": { "bank": "bank" }, "inputs": { "payout": "${id.id}", "cents": "${split.net}" } }
  ],
  "result": { "id": "${id.id}", "transfer": "${paid.transfer}" }
}
```

The test sends real requests, so sign-in, the body schema, idempotency and the status map are tested too. `"auth": "ana"` calls
as that user:

```json file=workflows/v1/payouts/create/create.test.json
{
  "connections": { "bank": { "baseUrl": "{{http}}", "apiKey": "made-up" } },
  "http": [{ "method": "POST", "path": "/transfers", "status": 201, "body": { "id": "t1" } }],
  "cases": [
    {
      "name": "pays the seller",
      "request": { "auth": "ana", "headers": { "Idempotency-Key": "k1" }, "body": { "cents": 1000 } },
      "expect": {
        "status": 201,
        "body": { "transfer": "t1" },
        "sql": [{ "sql": "SELECT seller, net, state FROM payouts", "rows": [{ "seller": "ana", "net": 975, "state": "asked" }] }]
      }
    },
    {
      "name": "pays once when the same request comes twice",
      "request": { "auth": "ana", "headers": { "Idempotency-Key": "k1" }, "body": { "cents": 1000 } },
      "expect": { "status": 201, "sql": [{ "sql": "SELECT COUNT(*) AS n FROM payouts", "rows": [{ "n": 1 }] }] }
    },
    {
      "name": "refuses a caller who did not sign in",
      "request": { "headers": { "Idempotency-Key": "k2" }, "body": { "cents": 1000 } },
      "expect": { "status": 401 }
    },
    {
      "name": "refuses an amount that is not a number",
      "request": { "auth": "ana", "headers": { "Idempotency-Key": "k3" }, "body": { "cents": "ten" } },
      "expect": { "status": 422 }
    }
  ]
}
```

The cases of a file run in order on one database, which is why the second one can find the row of the first.

```bash guide-test
blokctl check
blokctl test
blokctl test payouts/create        # only what has these words in its id or path
```

## Rules that hold for every input

Examples miss the input nobody thought of. A property is a rule over `input` and `output`, such as `"no cent is lost"` above.
BLOK calls the real handler on 200 generated inputs, and when one breaks the rule it looks for the smallest that still does:

```bash guide-test
blokctl test --properties
```

If `split.mjs` dropped the fraction of both parts with `Math.floor`, both cases above would still pass, and this would not:

```text
FAIL property "no cent is lost" (102 ms)
     does not hold
       holds: output.fee + output.net == input.cents
       smallest input (3 shrink steps, seed 1): {"cents":1,"rate":1}
       output: {"fee":0,"net":0}
```

Paste that input into the test file as a case, then fix the node. The inputs come from the contract's `input` schema, or from `"generate"` in the test file when most of them would end in an error. The same `--seed` gives the
same inputs.

Give a property to every node that moves money or changes state. The language has sums, lengths and `all`, `any` and `count`
over lists ([ADR 0040](../architecture/adr-0040-node-properties.md)). For the few nodes where a bug costs the most,
`blokctl prove` checks a proof written in Lean ([ADR 0043](../architecture/adr-0043-proved-nodes.md)).

## What if it dies halfway

`--faults` runs the workflow once per fault: a crash before and after each step that acts, a step delivered twice, a run stopped,
a step that fails for good. It fails when a run did not end once, did a step twice, or could not undo one:

```bash guide-test
blokctl test --faults workflows/payouts/create@1 --auth ana \
  --input '{"headers": {"Idempotency-Key": "k9"}, "body": {"cents": 1000}}'
```

A run it starts with `run/start@1` and waits for meets the same faults. One it does not wait for (`"wait": false`) is work of its own, so
give that workflow its own `--faults`; the report names it.

It uses the connections, the setup and the fake service of the workflow's test file. All the runs share one database, so the
workflow must take the same input more than once: a unique id made by a step, as here, and not one that comes in the body.

## In CI

```yaml
- run: blokctl check
- run: blokctl doctor --reuse
- run: blokctl test --properties --junit out/junit.xml
```

`--junit` writes a report most CI systems show. `blokctl check --json` and `blokctl test --json` are for scripts, and all of them
exit with an error when something failed.

Tests run on SQLite. For migrations or queries that only Postgres takes, name a server: each file gets a database of its
own there, dropped at the end.

```bash
blokctl test --db postgres://postgres@localhost/postgres     # or BLOK_TEST_DATABASE_URL
```

## Pitfalls

- **`missing_connection`**: a test never uses your saved connections. Name each one in the file, with made-up values.
- **A case that passes alone and fails after another** reads rows the other one left. Say so in the case, or use another file.
- **"never checked"** on a property: every generated input ended in an error. Narrow them with `"generate"`.
- **Do not change a rule to make it pass.** When a property fails, the node is wrong or the rule was never true; find out which.

## Learn more

- [Node test reference](../reference/node-test.md), [contract reference](../reference/contract.md).
- [Evaluating an AI workflow](evaluating-ai.md): scoring answers that are never twice the same.
- The Studio runs the same tests from the browser: [Studio](studio.md).
