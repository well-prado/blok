# Writing a workflow

A workflow is a JSON file: what starts it, the steps that run in order, and what it answers. This guide builds one that
takes an order: it writes to the database, takes stock, charges a card, sends a receipt, and puts everything back when
the card is refused. You can draw the same file in the [Studio](studio-workflows.md); every field is in the
[workflow reference](../reference/workflow.md).

| You want | Write |
|---|---|
| A step only sometimes | [`"if"` on the step](#run-a-step-only-sometimes) |
| One path or another | [a `conditions` entry](#choose-between-two-paths) |
| A step for each item of a list | [`"each"`](#repeat-a-step) |
| Page after page until there is no more | [`"each"` with `"until"`](#repeat-a-step) |
| Steps at the same time | [a `parallel` entry](#run-steps-at-the-same-time) |
| Several writes, all or none | [a `transaction` entry](#write-all-or-nothing) |
| To take a step back when a later one fails | [`"undo"`](#take-a-step-back) |
| To go on although a step failed | [`"catch"`](#when-a-step-fails) |
| The same steps in two workflows | [a workflow as a step](#use-a-workflow-as-a-step) |
| To wait for a person or another system | [a `wait` entry](#wait-for-something) |

## The example

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p migrations queries/{orders,stock,receipts} nodes/v1/charge workflows/v1/orders/place workflows/v1/receipts/send
```

```sql file=migrations/0001_shop.sql
CREATE TABLE stock (item TEXT PRIMARY KEY, amount INTEGER NOT NULL);
CREATE TABLE orders (id TEXT PRIMARY KEY, customer TEXT NOT NULL, state TEXT NOT NULL);
CREATE TABLE receipts (order_id TEXT PRIMARY KEY, email TEXT NOT NULL);
```

```sql file=queries/orders/add.sql
INSERT INTO orders (id, customer, state) VALUES (:id, :customer, 'placed')
```

```sql file=queries/orders/cancel.sql
UPDATE orders SET state = 'cancelled' WHERE id = :id
```

```sql file=queries/stock/take.sql
UPDATE stock SET amount = amount - :amount WHERE item = :item AND amount >= :amount
```

```sql file=queries/stock/give-back.sql
UPDATE stock SET amount = amount + :amount WHERE item = :item
```

```sql file=queries/receipts/add.sql
INSERT INTO receipts (order_id, email) VALUES (:order, :email)
```

The database steps need no code: `db/query@1` and `db/write@1` run those files. The card does. In a real app it is a
[connector](catalog.md); here it is a small node that refuses one test card, so the example needs no account:

```json file=nodes/v1/charge/charge.contract.json
{
  "id": "cards/charge@1",
  "description": "Charges a test card. The card card_refused is refused.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["order", "cents", "card"],
    "properties": {
      "order": { "type": "string", "minLength": 1 },
      "cents": { "type": "integer", "minimum": 1, "maximum": 10000000 },
      "card": { "type": "string", "enum": ["card_ok", "card_refused"] }
    }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["charge", "cents"],
    "properties": { "charge": { "type": "string" }, "cents": { "type": "integer" } }
  },
  "errors": ["card_refused"],
  "effects": ["payment"],
  "properties": [{ "name": "charges what was asked", "holds": "output.cents == input.cents" }],
  "reuse": { "checked": ["blokctl catalog search payment"], "why": "A test card, so this guide needs no account." }
}
```

```js file=nodes/v1/charge/charge.mjs
export default async function execute({ order, cents, card }) {
  if (card === "card_refused") {
    throw Object.assign(new Error("The bank refused the card."), { code: "card_refused" });
  }
  return { charge: `charge:${order}`, cents };
}
```

```json file=nodes/v1/charge/charge.test.json
{
  "cases": [
    { "name": "charges", "input": { "order": "o1", "cents": 990, "card": "card_ok" }, "expect": { "output": { "cents": 990 } } },
    { "name": "is refused", "input": { "order": "o1", "cents": 990, "card": "card_refused" }, "expect": { "error": "card_refused" } }
  ]
}
```

And the workflow:

```json file=workflows/v1/orders/place/place.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/place",
  "description": "Takes an order, its stock and its payment.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "status": 201,
      "auth": { "mode": "required" },
      "idempotency": { "required": true },
      "rateLimit": { "limit": 10, "per": "1m" },
      "errors": { "card_refused": 402, "sql_constraint_failed": 409, "sql_expect_failed": 409 },
      "body": {
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "email", "cents", "card", "items"],
        "properties": {
          "id": { "type": "string", "minLength": 1 },
          "email": { "type": "string" },
          "cents": { "type": "integer", "minimum": 1, "maximum": 10000000 },
          "card": { "type": "string", "enum": ["card_ok", "card_refused"] },
          "items": {
            "type": "array",
            "minItems": 1,
            "items": {
              "type": "object",
              "required": ["item", "amount"],
              "properties": { "item": { "type": "string" }, "amount": { "type": "integer", "minimum": 1 } }
            }
          }
        }
      }
    }
  },
  "steps": [
    {
      "transaction": "reserved",
      "steps": [
        {
          "name": "added",
          "node": "db/write@1",
          "inputs": { "query": "orders/add", "params": { "id": "${request.body.id}", "customer": "${auth.subject}" } },
          "undo": [
            { "name": "cancelled", "node": "db/write@1",
              "inputs": { "query": "orders/cancel", "params": { "id": "${request.body.id}" } } }
          ]
        },
        {
          "name": "taken",
          "node": "db/write@1",
          "each": "${request.body.items}",
          "inputs": {
            "query": "stock/take",
            "params": { "item": "${item.item}", "amount": "${item.amount}" },
            "expect": 1
          },
          "undo": [
            { "name": "returned", "node": "db/write@1", "each": "${request.body.items}",
              "inputs": { "query": "stock/give-back", "params": { "item": "${item.item}", "amount": "${item.amount}" } } }
          ]
        }
      ]
    },
    {
      "name": "paid",
      "node": "cards/charge@1",
      "inputs": { "order": "${request.body.id}", "cents": "${request.body.cents}", "card": "${request.body.card}" }
    },
    {
      "name": "receipt",
      "node": "workflows/receipts/send@1",
      "inputs": { "order": "${request.body.id}", "email": "${request.body.email}" },
      "catch": { "as": "noReceipt", "codes": ["bad_address"] }
    }
  ],
  "result": { "id": "${request.body.id}", "charge": "${paid.charge}", "receiptProblem": "${noReceipt.code}" },
  "response": { "absentAsNull": true }
}
```

Read it from the top. The trigger says who may call and what the body holds, so no step checks that again: a wrong body is
answered with a 422 that names each field, before the run starts. `errors` gives each error code its HTTP status.

## Names and templates

A step's output is read by its name: `${paid.charge}`. A template can also read:

| Template | What it is |
|---|---|
| `${request.body.id}` | The body, with `.query`, `.params`, `.headers`, `.cookies` and `.ip` beside it. |
| `${request.query['page[size]']}` | A name that is not just letters, digits, `-` and `_`. |
| `${auth.subject}` | Who is calling; the trigger needs `"auth": { "mode": "required" }`. |
| `${item}` | The current item of an `each`. |
| `${env.BLOK_PUBLIC_REGION}` | A plain setting. Secrets never go in templates: see [connections](connections.md). |

A string that is one template keeps its type, so `"${request.body.cents}"` is a number. `blokctl check` reads every
template against the contracts, and refuses a name or a type that does not fit.

## Run a step only sometimes

`"if"` takes `==`, `!=`, `<`, `>`, `&&`, `||` and `!`. A path that reads nothing equals `null`:

```json
{ "name": "discount", "node": "coupons/apply@1", "if": "${request.body.coupon} != null",
  "inputs": { "coupon": "${request.body.coupon}" } }
```

A step that was skipped has no output, so whatever reads it needs the same `if`, or asks `${discount} != null` first.
`blokctl check` says so when one is missing.

The same goes for a value that may be null. `blokctl check` refuses `${order.rows.0.customer.name}` when `customer` may be null, and with `--db`
warns when `customer` is a `jsonb` column, whose type the database does not know. Test it with an `if` or a `fail`, or give the column a type in the step's `output`.

Sometimes you know that a column is never null and the database cannot, as with the answer of a SQL function that always builds an object. Say so once, in the
comments at the top of the query:

```sql
-- blok:not-null subscriber, total
SELECT subscriber_card(id) AS subscriber, total FROM subscriptions WHERE id = :id
```

Every workflow that reads the query then takes those columns as never null, and so do the types in `.blok/queries.d.ts` and `.blok/queries.json`. Several such lines
add up; one after the SQL begins does not count. `blokctl check` refuses a name the query does not return, and `blokctl test` fails a case in which a declared column is null.

A query may also find nothing. `blokctl check` warns when a workflow reads a field of a row that may not be there, such as `${user.rows.0.email}` of a `SELECT` by id.
Answer that case with a `fail` whose `if` is `${user.rows.0} == null`, put the read under `${user.rows.0} != null`, or set `"expect": 1` on the step, which then fails
with `sql_expect_failed`. A total such as `count(*)` always returns a row, so it is not told.

To end the run on purpose, use a `fail` entry. Its code goes in the trigger's `errors` like any other:

```json
{ "fail": "order_not_found", "if": "${found.rows.0} == null", "message": "There is no order ${request.params.id}." }
```

## Choose between two paths

The first condition that holds runs, and `else` when none does:

```json
{ "conditions": [
  { "if": "${request.body.cents} > 100000",
    "steps": [{ "name": "review", "node": "workflows/orders/ask-manager@1", "inputs": { "id": "${request.body.id}" } }] },
  { "else": [{ "name": "review", "node": "data/map@1", "inputs": { "approved": true } }] }
] }
```

A step that every branch makes under the same name can be read after the block.

## Repeat a step

`"each"` runs the step once per item, and its output is the list of outputs, in order. `"concurrency": 5` runs five at a
time.

With `"until"` it is a loop that stops: items run one by one, each can read what the one before answered under the step's own
name, and no other starts after the condition holds. This is how to follow a cursor, for at most the length of the list:

```json
[
  { "name": "limit", "node": "data/map@1", "inputs": { "pages": [1, 2, 3, 4, 5] } },
  { "name": "page", "node": "shop/list-orders@1", "each": "${limit.pages}",
    "until": "${page.next} == null", "inputs": { "after": "${page}" } }
]
```

For a list of thousands, queue a job per item instead ([queues](queues.md)): each one then retries and fails alone.

## Run steps at the same time

```json
{ "parallel": [
  { "name": "customer", "node": "db/query@1", "inputs": { "query": "customers/one", "params": { "id": "${auth.subject}" } } },
  { "name": "prices", "node": "http/request@1", "inputs": { "path": "/prices" } }
] }
```

What comes after the group starts when all of them ended. They cannot read each other.

## Write all or nothing

In a `transaction` entry the writes commit together or not at all. In the example, `"expect": 1` makes `stock/take` fail
with `sql_expect_failed` when there is not enough of an item, and then no order and no other item was written either.

Only database steps go inside: a rollback cannot take back an e-mail. `queue/enqueue@1` is one of them, so a job queued there
exists only if the rest was written.

## When a step fails

In this order:

1. **It tries again**, if the node's contract lists the error in `retryable` (the service was away). The wait grows each time.
   `"retries": 2` on the step sets how often, and `0` turns it off. An `http` route answers `202 {"status": "retrying"}` while it goes on.
2. **`"onError"` entries run**, once no try is left. They read `${error.code}`, `${error.message}` and `${error.details}`.
   They do not save the run. To be told about any failed run, use one [`runs` trigger](failed-runs.md) instead of
   repeating this in each step.
3. **`"catch"` saves the run**, if the step has it. The example goes on without a receipt: the order is paid, and a wrong
   address must not refund it. `${noReceipt.code}` is the error, and null when there was none.
4. **Otherwise the run fails**: the finished steps are undone and the caller gets the error.

A step that failed for good is not tried again in that run, not even when its `onError`, or a branch beside it, meets a passing
error and is. For more tries, list the error in the node's `retryable` and raise `"retries"`. A run that ended `failed` or `stuck` can
[go on by hand](running-again.md), and then its failed step is tried again; one whose steps were undone runs again as a new run. Until the run ends, BLOK stores the text and details of the
error; with [`neverStore`](storing-nothing.md) on the step it stores neither.

## Take a step back

`"undo"` holds the entries that take a step back. When a later step fails for good, BLOK runs them, last step first. In the
example a refused card gives the stock back and cancels the order. The undo also runs when the run is
[stopped](stopping-runs.md) or passes its [time limit](time-limits.md), and goes on after a crash. An undo that fails for good
leaves the run `stuck`, for a person to look at.

Give every step that acts outside the database an undo, or put it after the steps that can fail, as the charge is here.
`blokctl check` warns (`no-undo`) when neither is so.

BLOK keeps the progress of a run like this one in the database, so a process that dies leaves nothing half done: another one
goes on from the last finished step. What a step read before another acted outside is kept too, and is not read again. So is a
step that failed for good: if the process dies while its `onError` runs, the run goes on with that `onError` and fails. All this
costs a few writes, so a workflow that only reads runs without it. There is nothing to turn on: the `effects` of its nodes decide
([concepts](../concepts.md)).

## Use a workflow as a step

A workflow can be the `node` of a step. It runs inside the same run, its `result` is the step's output, and its undos count.
Without a trigger, it says what it takes in `"input"`:

```json file=workflows/v1/receipts/send/send.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "receipts/send",
  "description": "Keeps a receipt for an order, to an address that exists.",
  "version": "1.0.0",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["order", "email"],
    "properties": { "order": { "type": "string" }, "email": { "type": "string" } }
  },
  "steps": [
    { "name": "address", "node": "validate/email@1", "inputs": { "email": "${request.body.email}" } },
    { "fail": "bad_address", "if": "${address.valid} == false", "message": "${request.body.email} is not an e-mail address." },
    { "name": "kept", "node": "db/write@1",
      "inputs": { "query": "receipts/add", "params": { "order": "${request.body.order}", "email": "${request.body.email}" } } }
  ],
  "result": { "sent": true }
}
```

| You want | Use |
|---|---|
| Its answer now, as part of this run | The workflow's id as `node`. |
| A run of its own, with its own history, that this one may wait for | `run/start@1`. |
| It done later, at the pace of a queue | [`queue/enqueue@1`](queues.md). |

## Wait for something

```json
{ "name": "delivered", "wait": { "event": "delivered", "timeout": "3d" } }
```

The run stops there and holds no process, for days if need be, until `run/signal@1` or
`POST /__blok/api/runs/<id>/signals/delivered` tells it. What came is `${delivered.payload}`. Always give it a `timeout`:
past it the run fails, or goes on with `"onTimeout": "continue"`. To ask a person, use [approvals](approvals.md).

## Test it

A test beside the workflow sends requests through the app's own router ([testing](testing.md)):

```json file=workflows/v1/orders/place/place.test.json
{
  "setup": [{ "sql": "INSERT INTO stock (item, amount) VALUES ('mug', 5), ('pen', 1)" }],
  "cases": [
    {
      "name": "takes the order",
      "request": {
        "auth": "ana",
        "headers": { "Idempotency-Key": "k1" },
        "body": { "id": "o1", "email": "ana@example.com", "cents": 990, "card": "card_ok", "items": [{ "item": "mug", "amount": 2 }] }
      },
      "expect": {
        "status": 201,
        "body": { "id": "o1", "charge": "charge:o1", "receiptProblem": null },
        "sql": [{ "sql": "SELECT amount FROM stock WHERE item = 'mug'", "rows": [{ "amount": 3 }] }]
      }
    },
    {
      "name": "writes nothing when an item is short",
      "request": {
        "auth": "ana",
        "headers": { "Idempotency-Key": "k2" },
        "body": { "id": "o2", "email": "ana@example.com", "cents": 990, "card": "card_ok",
          "items": [{ "item": "mug", "amount": 1 }, { "item": "pen", "amount": 9 }] }
      },
      "expect": {
        "status": 409,
        "sql": [
          { "sql": "SELECT amount FROM stock WHERE item = 'mug'", "rows": [{ "amount": 3 }] },
          { "sql": "SELECT id FROM orders WHERE id = 'o2'", "rows": [] }
        ]
      }
    },
    {
      "name": "puts everything back when the card is refused",
      "request": {
        "auth": "ana",
        "headers": { "Idempotency-Key": "k3" },
        "body": { "id": "o3", "email": "ana@example.com", "cents": 990, "card": "card_refused", "items": [{ "item": "mug", "amount": 1 }] }
      },
      "expect": {
        "status": 402,
        "sql": [
          { "sql": "SELECT amount FROM stock WHERE item = 'mug'", "rows": [{ "amount": 3 }] },
          { "sql": "SELECT state FROM orders WHERE id = 'o3'", "rows": [{ "state": "cancelled" }] }
        ]
      }
    },
    {
      "name": "keeps the order when the receipt has nowhere to go",
      "request": {
        "auth": "ana",
        "headers": { "Idempotency-Key": "k4" },
        "body": { "id": "o4", "email": "nowhere", "cents": 990, "card": "card_ok", "items": [{ "item": "mug", "amount": 1 }] }
      },
      "expect": {
        "status": 201,
        "body": { "receiptProblem": "bad_address" },
        "sql": [{ "sql": "SELECT order_id FROM receipts WHERE order_id = 'o4'", "rows": [] }]
      }
    }
  ]
}
```

```bash guide-test
blokctl check
blokctl test
```

## Keep in mind

- **One workflow is one behaviour.** Another address for the same one goes in the trigger's `"aliases"`, not in a copied file.
- **Name it like its path**, `orders/place`, and describe it in one sentence: `blokctl doctor --workflows` checks both.
- **A new version reaches new runs only.** A run that is under way ends on the version it started with.
- **Prefer a ready node to one of your own**: see [ready parts](catalog.md).

## Learn more

- [Testing](testing.md), [queues](queues.md), [stopping a run](stopping-runs.md), [time limits](time-limits.md).
- [Workflow reference](../reference/workflow.md): every field of the file.
- [How big projects stay modular](modular-projects.md).
