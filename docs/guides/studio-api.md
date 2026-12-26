# The Studio API

`/__blok/api/v1` is what the Studio reads, and a script of yours can read it too (ADR 0072). It is the same API in `blokctl dev`, on a server
and in BLOK Cloud. This guide asks it about one run: an order that waits for an approval.

```bash guide-test
blokctl init orders --runtimes runtime.nodejs
cd orders
mkdir -p workflows/v1/orders/approve
```

```json file=workflows/v1/orders/approve/approve.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/approve",
  "description": "Gives an order a number, waits for a person and answers what they said.",
  "trigger": { "http": { "method": "POST", "path": "/orders", "auth": { "mode": "public" }, "errors": { "random_unavailable": 503 } } },
  "steps": [
    { "name": "number", "node": "id/uuid@1" },
    { "name": "approval", "wait": { "event": "approval", "timeout": "2d" } },
    {
      "name": "thanks",
      "if": "${approval.payload.ok} == true",
      "node": "data/map@1",
      "inputs": { "data": "Order ${number.id} approved" }
    }
  ],
  "result": { "order": "${number.id}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
api=http://127.0.0.1:3000/__blok/api

curl -s "$api/v1"      # the version, what you may do here, what this app keeps
run=$(curl -s -X POST http://127.0.0.1:3000/orders | grep -o '"runId":"[^"]*"' | cut -d'"' -f4)
curl -s "$api/v1/runs/$run" > waiting.json
cat waiting.json
grep -q '"status":"waiting"' waiting.json

# Approve it. The run goes on by itself, and the wait's output is what the signal carried.
curl -s -X POST "$api/runs/$run/signals/approval" -H 'content-type: application/json' -d '{"ok": true}'
curl -s -X POST "$api/runs/$run/resume" > /dev/null
curl -s "$api/v1/runs/$run" > done.json
grep -q '"status":"completed"' done.json
grep -q '"payload":{"ok":true}' done.json
kill %1
```

## What a run answers

| Field | What it is |
|---|---|
| `run` | Its id, workflow, `status`, times, error, `attempt`, `retryAtMs` when it will try again, `waitingUntilMs`, `input` and `output`. |
| `workflow` | The workflow it executed, to draw it. |
| `workflowFrom` | `run`: the plan the run started with. `now`: no plan was kept, so this is the workflow loaded now. |
| `workflowIsCurrent` | Whether a new run would take the same workflow. `null` when the run kept no plan. |
| `steps` | Every step in the workflow's order, and the steps of undos after them. |
| `moreSteps` | `true` when the run has more than the 2,000 steps answered. |

`status` is `running`, `waiting`, `retrying` (a passing error, and another try is due), `queued`, `unwinding`, `stuck`, `completed`, `failed`,
`compensated` or `abandoned`. A waiting run is not a failed one.

| Of a step | What it is |
|---|---|
| `path` | Its key in the run, the same on every retry: `charge`, `pay:charge` inside a called workflow, `fan[1]` of an `each`, `c3:yes` inside the fourth entry. |
| `kind` | `step`, `wait` or `undo`. |
| `state` | `succeeded`, `failed`, `running`, `waiting`, `interrupted` (it started and the run ended with no word of it) or `not_run`. |
| `startedAtMs`, `durationMs`, `attempts`, `error` | When it first started, how long it took, how often it started and its error code. |
| `caught` | Its `catch` took the error and the run went on. |
| `undo` | `running`, `done` or `failed`, once its undo started. |
| `event`, `untilMs` | What a wait waits for, and when it is due. |
| `childRunId` | The run a `run/start@1` step started. |

A value is `{ "kept": true, "value": .. }`, or `{ "kept": false }` when the app stored none: a run with no effect and no `wait` keeps its steps and
times only. Secrets are hidden as everywhere (`"redact"` in blok.json). Under `blokctl serve` the API asks for a token with the `blok:studio`
scope, like all of `/__blok`.
