# Background work that starts at once

A workflow with a `channel` trigger runs in the background when a channel speaks. Use it when a table already
holds the work (rows that are ready, messages to send) and a cron would find it too late. It starts a few
milliseconds after the commit.

| Use | When |
|---|---|
| `channel` | The rows are the list, and one run takes all that are ready. |
| [`queue`](queues.md) | Each thing to do is a job of its own, with its retries and its dead letters. |
| [`cron`](queues.md) | The time is what matters. |

## Example: orders to pack

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p migrations queries/orders workflows/v1/orders/add workflows/v1/orders/list workflows/v1/orders/pack
```

```sql file=migrations/0001_orders.sql
CREATE TABLE orders (id TEXT PRIMARY KEY, status TEXT NOT NULL);
```

```sql file=queries/orders/add.sql
INSERT INTO orders (id, status) VALUES (:id, 'new')
```

```sql file=queries/orders/list.sql
SELECT id, status FROM orders ORDER BY id
```

```sql file=queries/orders/pack.sql
UPDATE orders SET status = 'packed' WHERE status = 'new'
```

The route writes the order and tells the channel in one transaction. The message leaves when the transaction commits, and not at
all when it rolls back:

```json file=workflows/v1/orders/add/add.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/add",
  "description": "Takes an order and tells who packs them.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "errors": { "invalid_input": 400 },
      "body": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }
    }
  },
  "steps": [
    {
      "transaction": "write",
      "steps": [
        {
          "name": "added",
          "node": "db/write@1",
          "inputs": { "query": "orders/add", "params": { "id": "${request.body.id}" } }
        },
        { "name": "told", "node": "realtime/publish@1", "inputs": { "channel": "orders" } }
      ]
    }
  ],
  "result": { "ok": true }
}
```

This one starts when the channel speaks, and packs every new order it finds:

```json file=workflows/v1/orders/pack/pack.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/pack",
  "description": "Packs the orders that are new.",
  "version": "1.0.0",
  "trigger": { "channel": { "on": ["orders"], "every": "1m" } },
  "steps": [{ "name": "packed", "node": "db/write@1", "inputs": { "query": "orders/pack" } }]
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

Background work runs under `--workers`. The order is packed long before the minute of `every` is over:

```bash guide-test
blokctl check
blokctl dev --workers --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -sf http://127.0.0.1:3000/orders -H 'content-type: application/json' -d '{"id":"o1"}'
for i in $(seq 50); do
  status=$(curl -sf http://127.0.0.1:3000/orders | jq -r '.[0].status')
  if [ "$status" = packed ]; then break; fi
  sleep 0.1
done
test "$status" = packed
kill %1
```

## The trigger

| `channel` | |
|---|---|
| `on` | The channels that start the workflow. Plain names: there is no request to read. |
| `every` | Also runs after this long with no message (15 seconds; from 1 second to 1 hour). |
| `body` | The `${request.body}` of every run. |

- **One run at a time, over every replica.** What is said during a run starts one more run after it, not one for each message.
- **It also runs when it starts**, for what was said while the app was down.
- **When the replica that runs it dies**, another takes over within about 20 seconds. One that stops with SIGTERM hands
  it over within 5 seconds, or `every` when that is shorter.
- **Nobody outside publishes to these channels** through `/__blok/realtime`, unless blok.json `realtime.authorize` has a rule for them.
- `BLOK_CRONS=off` stops these and the crons in that process.

[Live routes](live-routes.md) lists every way to tell a channel, plain SQL included.

## Pitfalls

- **Read the database, not the message.** The run does not get what was published. A message may be lost, and `every` finds its rows.
- **Take what is there, up to a limit.** With more left over, tell the channel again from the workflow, under an `if` that
  says so. `blokctl check` refuses a workflow that always tells its own channel, because it would never stop.
- **Claim rows before an outside effect** ([`db/claim@1`](queues.md), or an `UPDATE` that marks them). A process paused in the middle of a run
  can overlap with the one that replaced it.
- **A run that waits or retries does not hold the next one.** Mark the rows it took, so the next run leaves them alone.
- **An app that is asleep does not wake up for `every`.** It runs once when it wakes.
