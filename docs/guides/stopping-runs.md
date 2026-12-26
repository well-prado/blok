# Stopping a run

A run can stop halfway because somebody asked: the customer gave up, the order was wrong, a newer run takes its place.
It starts no more steps, undoes the ones that finished, and ends `cancelled`, with who asked and why.

| From | How |
|---|---|
| A workflow | The step [`run/cancel@1`](#from-a-workflow), by run id or by key. |
| Studio or a script | `POST /__blok/api/runs/<id>/cancel` or `/__blok/api/keys/<key>/cancel`. |
| The terminal | `blokctl cancel <run id> --reason "wrong order"`. |

## Example: an order that waits for its payment

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p migrations queries/orders workflows/v1/orders/{expect,create,cancel,list}
```

```sql file=migrations/0001_orders.sql
CREATE TABLE orders (id TEXT PRIMARY KEY, stock TEXT NOT NULL);
```

```sql file=queries/orders/hold.sql
INSERT INTO orders (id, stock) VALUES (:id, 'held')
```

```sql file=queries/orders/release.sql
UPDATE orders SET stock = 'released' WHERE id = :id
```

```sql file=queries/orders/list.sql
SELECT id, stock FROM orders ORDER BY id
```

One run follows each order. It holds the stock, says how to give it back in `undo`, and waits for the payment:

```json file=workflows/v1/orders/expect/expect.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/expect",
  "description": "Holds the stock of an order until it is paid.",
  "version": "1.0.0",
  "steps": [
    {
      "name": "held",
      "node": "db/write@1",
      "inputs": { "query": "orders/hold", "params": { "id": "${request.body.id}" } },
      "undo": [
        {
          "name": "released",
          "node": "db/write@1",
          "inputs": { "query": "orders/release", "params": { "id": "${request.body.id}" } }
        }
      ]
    },
    { "name": "paid", "wait": { "event": "paid", "timeout": "3d" } }
  ],
  "result": { "paid": true }
}
```

The route starts it under a key made from the order, so nobody has to keep the run's id:

```json file=workflows/v1/orders/create/create.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/create",
  "description": "Takes an order.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "errors": { "invalid_input": 400, "run_key_busy": 409, "child_failed": 500 },
      "body": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }
    }
  },
  "steps": [
    {
      "name": "started",
      "node": "run/start@1",
      "inputs": {
        "workflow": "workflows/orders/expect@1",
        "input": { "id": "${request.body.id}" },
        "key": "order:${request.body.id}",
        "onBusy": "fail",
        "wait": false
      }
    }
  ],
  "result": { "ok": true }
}
```

### From a workflow

```json file=workflows/v1/orders/cancel/cancel.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/cancel",
  "description": "Stops waiting for an order and gives its stock back.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders/:id/cancel",
      "errors": { "invalid_input": 400, "run_not_found": 404, "run_already_finished": 409 }
    }
  },
  "steps": [
    {
      "name": "stopped",
      "node": "run/cancel@1",
      "inputs": { "key": "order:${request.params.id}", "reason": "The customer gave up." }
    }
  ],
  "result": { "status": "${stopped.status}" }
}
```

```json file=workflows/v1/orders/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/list",
  "description": "Lists the orders.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/orders" } },
  "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "orders/list" } }],
  "result": "${found.rows}"
}
```

A worker (`--workers`) undoes the steps of a run that was waiting:

```bash guide-test
blokctl check
blokctl dev --workers --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

stock() {
  for i in $(seq 100); do
    now=$(curl -sf http://127.0.0.1:3000/orders | jq -r '.[0].stock')
    if [ "$now" = "$1" ]; then return 0; fi
    sleep 0.1
  done
  return 1
}

curl -sf http://127.0.0.1:3000/orders -H 'content-type: application/json' -d '{"id":"o1"}'
stock held
curl -sf -X POST http://127.0.0.1:3000/orders/o1/cancel
stock released
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/orders/o1/cancel)" = 404
kill %1
```

## What stops, and when

- **A run that waits, retries or stands in line** stops at once. With nothing to undo it is `cancelled` in the same call.
- **A step that is working goes on to its end.** The next one does not start, in whichever replica the run is. BLOK does not cut a step
  in half, since a charge cut in half may have gone through.
- **The runs it started stop too**, with the same reason. A child stopped alone fails the step that waits for it with `child_failed`.
- **A `transaction` block** commits whole or not at all.
- `onError` and `catch` do not run: nothing failed.
- **A queue job** or a stream record whose run was stopped is done. It is not tried again and is not a dead letter.
- An undo that fails leaves the run `stuck`, as after any failure.

`"undo": false` (`--no-undo` in the terminal) keeps what the steps did.

## The answers

| Answer | Meaning |
|---|---|
| `cancelled` (200) | It ended. Asking again gives the same answer. |
| `cancelling` (202) | It stops before its next step, or a worker still undoes its steps. |
| `run_not_found` (404) | No such run, or no unfinished run holds the key. |
| `run_already_finished` (409) | It ended by itself before. |

A caller that was waiting for the run gets 409 `run_cancelled`. `/metrics` counts these runs with
`status="cancelled"`, apart from `error`, so they do not set off an alert on failures.

## Pitfalls

- **Give each step with an outside effect an `undo`.** Without one, stopping the run leaves the effect behind.
- **A run without effects, waits or undos is not stored**, so there is nothing to stop. It answers in the same request anyway.
- **By key, `run/cancel@1` stops the run that holds the key now.** When the step runs again after a crash it answers for the same run and does not
  touch the next one.
