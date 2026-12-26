# Pausing a workflow, and turning a step off

A provider is down, or a queue's workflow writes something wrong. Pause the workflow: it starts nothing until you resume it, on every replica
and after a restart. What was already running goes on to its end.

## Pause it

`$TOKEN` is a token with the scope `blok:studio`. `blokctl serve` answers here with `--studio`. Under `blokctl dev` no token is needed.

```bash
# "reason" may be left out.
curl -X PUT $APP/__blok/api/v1/pauses/workflows/orders/create@1 \
  -H "authorization: Bearer $TOKEN" -d '{ "reason": "The provider is down." }'

# Who paused what, when and why.
curl $APP/__blok/api/v1/pauses -H "authorization: Bearer $TOKEN"

# Let it start again.
curl -X DELETE $APP/__blok/api/v1/pauses/workflows/orders/create@1 -H "authorization: Bearer $TOKEN"
```

A pause holds on the replica you asked at once, and on the others within 2 seconds. Pausing twice keeps the first pause.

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

- **Open runs end.** One that waits, retries or undoes its steps goes on. To end one, [stop it](stopping-runs.md).
- **Only the trigger is paused.** A workflow that calls this one as a step, or starts it with `run/start@1`, still does.
- **A new version is not paused.** The pause is of one id: `orders/create@1`, not `orders/create@2`.
- **A job with a `ttl` may still expire** in the queue, and a stream's `retention` still deletes its old records. For a long pause, look at both.
- **Jobs that wait for a paused workflow do not keep the app awake** where it sleeps when it has nothing to do.
- Say it your way with the code `workflow_paused` in blok.json `"defaults": { "errorBody": [..] }`, as any other error of BLOK.

## Turn one step off

`"off": true` on a step makes every run go past it, as if its `if` did not hold:

```json
{ "name": "notify", "node": "slack/send@1", "off": true, "inputs": { "text": "New order" } }
```

- It is part of the file, so it goes to production as any other edit does.
- **`blokctl check` refuses what still reads its output** (`step-off`): turn that off too, or take the read out.
- What is inside a step that is off is not checked, so you may leave one half written. It is checked once it is on.
- A run shows it as `not_run`, with `"off": true`. Runs already open keep the version they started with.
