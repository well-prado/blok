# Pausing a workflow, and turning a step off

A provider is down, or a queue's workflow writes something wrong. Pause the workflow: it starts nothing until you resume it, on every replica
and after a restart. What was already running goes on to its end.

## Pause it

A route that takes orders, with a step already turned off (see [the end](#turn-one-step-off)):

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
```

```json file=workflows/v1/orders/create/create.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/create",
  "description": "Takes an order.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/orders", "errors": { "random_unavailable": 503 } } },
  "steps": [
    { "name": "order", "node": "id/uuid@1" },
    { "name": "notify", "node": "slack/send@1", "off": true, "inputs": { "text": "New order" } }
  ],
  "result": { "id": "${order.id}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 &
curl -sf --retry 60 --retry-delay 1 --retry-all-errors http://localhost:3000/health >/dev/null
```

Pause it by its id. `"reason"` may be left out:

```bash guide-test
PAUSES=http://localhost:3000/__blok/api/v1/pauses
curl -sf -X PUT $PAUSES/workflows/orders/create@1 -d '{ "reason": "The provider is down." }'

# Who paused what, when and why.
curl -sf $PAUSES | grep "The provider is down."

# It takes no order: 503, `workflow_paused`.
curl -s -X POST http://localhost:3000/orders | grep workflow_paused
```

Let it start again:

```bash guide-test
curl -sf -X DELETE $PAUSES/workflows/orders/create@1
curl -sf -X POST http://localhost:3000/orders | grep '"id"'
```

In production `blokctl serve --studio` answers at the same address, and each call sends
`-H "authorization: Bearer $TOKEN"`, a token with the scope `blok:studio`.

A pause holds on the replica you asked at once, and on the others a few milliseconds later. A replica that cannot hear of it from
the database (behind a pooler in transaction mode with no direct address) looks every 2 seconds. Pausing twice keeps the first pause.

## What each trigger does meanwhile

| Trigger | While paused | Once resumed |
|---|---|---|
| `http` | Answers 503 `workflow_paused`. No limit is spent and no idempotency key is kept. | Takes requests. |
| `mcp` | The tool answers an error, `workflow_paused`. | Takes calls. |
| `cron` | Does not fire. | Fires at its next time. The times that passed are not made up for. |
| `queue` | Jobs wait in the queue. | Runs them all, in their order. |
| `stream` | The group stays at its offset. | Goes on from there. |
| `channel` | Does not run. | Runs at the next notice, or after its `every`, and finds what the database holds. |
| `runs` | Failures of meanwhile are not told. | Hears of the next ones. |
| `release` | Not run for the versions published meanwhile. | Runs for the version in force at the next start of the app. |

- **Open runs end.** One that waits, retries or undoes its steps goes on. To end one, [stop it](stopping-runs.md).
- **Only the trigger is paused.** A workflow that calls this one as a step, or starts it with `run/start@1`, still does.
- **A new version is not paused.** The pause is of one id: `orders/create@1`, not `orders/create@2`.
- **A job with a `ttl` may still expire** in the queue, and a stream's `retention` still deletes its old records. For a long pause, look at both.
- **Jobs that wait for a paused workflow do not keep the app awake** where it sleeps when it has nothing to do.
- Say it your way with the code `workflow_paused` in blok.json `"defaults": { "errorBody": [..] }`, as any other error of BLOK.

## Turn one step off

`"off": true` on a step makes every run go past it, as if its `if` did not hold. The step `notify` above needs a node the project does
not have yet, and the order is taken all the same.

- It is part of the file, so it goes to production as any other edit does.
- **`blokctl check` refuses what still reads its output** (`step-off`): turn that off too, or take the read out.
- What is inside a step that is off is not checked, so you may leave one half written. It is checked once it is on.
- A run shows it as `not_run`, with `"off": true`. Runs already open keep the version they started with.
