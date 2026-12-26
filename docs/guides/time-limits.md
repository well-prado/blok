# Time limits

Each step can have a limit (its contract's `timeoutMs`) and so can each `wait`. A `timeout` on the workflow limits the
whole run, however many steps, retries and waits it has. A run that goes past it starts no more steps, undoes the ones that finished,
and fails with `run_timeout`.

```json
{ "name": "orders/expect", "timeout": "2d", "steps": [] }
```

| `timeout` | What counts |
|---|---|
| `"10m"` | Everything since the run was made: steps, retries, waits, and the time in line for its key. |
| `{ "running": "10m" }` | The same without the waits and the line. For a run that waits days for a person but should work for minutes. |
| `{ "total": "3d", "running": "10m" }` | Both; the first one to pass ends the run. |
| `"none"` | No limit, in a project that has a default. |

A default for every workflow that says nothing goes in `blok.json`:

```json
{ "defaults": { "timeout": { "running": "30m" } } }
```

In a TypeScript workflow it is an option, `workflow({ timeout: "10m", trigger: .. }, ..)`, and in a Rust one an attribute,
`#[workflow(timeout = "10m")]` or `#[workflow(timeout(running = "10m"))]`.

## Example: an order nobody pays

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p migrations queries/orders workflows/v1/orders/{create,list}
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

The run holds the stock and waits for the payment. The limit is three seconds here, so you can watch it pass:

```json file=workflows/v1/orders/create/create.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/create",
  "description": "Holds the stock of an order until it is paid.",
  "version": "1.0.0",
  "timeout": "3s",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "body": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }
    }
  },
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
    { "name": "paid", "wait": { "event": "paid" } }
  ],
  "result": { "paid": true }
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

The stock is held at first. A worker (`--workers`) wakes the run when its time is over, and gives the stock back:

```bash guide-test
blokctl check
blokctl dev --workers --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

stock() {
  for i in $(seq 200); do
    now=$(curl -sf http://127.0.0.1:3000/orders | jq -r '.[0].stock')
    if [ "$now" = "$1" ]; then return 0; fi
    sleep 0.1
  done
  return 1
}

curl -sf http://127.0.0.1:3000/orders -H 'content-type: application/json' -d '{"id":"o1"}'
stock held
stock released
curl -sf http://127.0.0.1:3000/__blok/runs | grep -q run_timeout
kill %1
```

## What happens when the time is over

- **A step that is working goes on to its end.** The next one does not start. BLOK does not cut a step in half, since a charge cut in half may have
  gone through. If it was the last step, the run is complete: late, but done.
- **A run that waits, retries or stands in line** ends at once, when a worker wakes it.
- **The finished steps are undone**, and **the runs it started stop**, as when [a run is stopped](stopping-runs.md).
- **`onError` and `catch` do not run**: the step did not fail, the run did.
- **An http route answers 504** with the code `run_timeout`. Its `errors` can give the code another status.
- **A crash does not start the clock again.** It counts from the moment the run was made, on any replica.

## Pitfalls

- **A workflow called as a step runs in its caller's time.** Its own `timeout` counts when it runs by itself or through `run/start@1`.
- **`resume` does not help a run whose time is over**, since it is as old as before. [Run it again](running-again.md): the new run has a new clock.
- **A wait must fit.** `blokctl check` refuses a `wait` as long as the whole run may take, and a step's `deadline` longer than the limit.
- **To limit one step**, set `timeoutMs` in its node's contract: that cuts the call, and the step fails with `timeout`.
