# When a run fails

A workflow with a `runs` trigger starts when a run of another workflow fails for good. It sends the mail, writes to
Slack or opens the ticket. You write it once, and it hears about every workflow of the app: routes, queues, crons and streams.

| Use | When |
|---|---|
| `runs` | Something has to happen for each failure, or for one kind of workflow. |
| A step's `onError` | Only that step's failure matters, and what to do depends on it. |
| [`obs add alerting`](own-observability.md) | A rate matters: "over 5% of the requests failed in 10 minutes". |

## Example: a mail for each failure

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl add block @blok/mail --db resend
mkdir -p queries/orders workflows/v1/orders/charge workflows/v1/alerts/failed
```

This job reads a table that nobody made, so it fails:

```sql file=queries/orders/charge.sql
UPDATE orders SET status = 'charged' WHERE id = :id
```

```json file=workflows/v1/orders/charge/charge.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/charge",
  "description": "Charges an order.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders/:id/charge",
      "idempotency": { "required": true },
      "rateLimit": { "limit": 10, "per": "1m" },
      "body": { "type": "object", "properties": {} }
    }
  },
  "steps": [
    {
      "name": "charged",
      "node": "db/write@1",
      "inputs": { "query": "orders/charge", "params": { "id": "${request.params.id}" } }
    }
  ],
  "result": { "ok": true }
}
```

And this one mails who has to know:

```json file=workflows/v1/alerts/failed/failed.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "alerts/failed",
  "description": "Mails the team when a run fails.",
  "version": "1.0.0",
  "trigger": { "runs": { "workflows": ["orders/*"] } },
  "steps": [
    {
      "name": "mail",
      "node": "mail/send-template@2",
      "inputs": {
        "to": "team@example.com",
        "template": "run-failed",
        "subject": "${request.body.workflow} failed",
        "text": "Run ${request.body.runId} failed in the step ${request.body.step}: ${request.body.error.message} (${request.body.error.code}). Failures like it: ${request.body.count}."
      },
      "connect": { "mail": "mail" }
    }
  ],
  "result": { "sent": true }
}
```

It runs under `--workers`. Without a key, `dev` writes the mail to a folder:

```bash guide-test
blokctl dev --workers --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -s -X POST http://127.0.0.1:3000/orders/o1/charge -H 'content-type: application/json' \
  -H 'idempotency-key: k1' -d '{}'
for i in $(seq 100); do
  if grep -ql 'Subject: workflows/orders/charge@1 failed' .blok/mail-outbox/*.eml 2>/dev/null; then break; fi
  sleep 0.1
done
grep -l 'Subject: workflows/orders/charge@1 failed' .blok/mail-outbox/*.eml
kill %1
```

For Slack, `blokctl add connector slack` and change the step:

```json
{
  "name": "tell",
  "node": "slack/send-message@1",
  "inputs": { "channel": "#alerts", "text": "${request.body.workflow} failed: ${request.body.error.message}" },
  "connect": { "slack": "slack" }
}
```

## The trigger

| `runs` | |
|---|---|
| `on` | What starts it: `failed`, `stuck`, `deadline_missed`. The first two when absent. |
| `workflows` | The names it hears about (`billing/charge`), or how they begin (`billing/*`). Every workflow when absent. |

| It happened | When |
|---|---|
| `failed` | No try is left, and what the run did is undone. A run that will be tried again is not told yet. |
| `stuck` | A person has to look: an undo failed, a run kills its process each time, or a stream's record has failed 5 times and, with no `maxAttempts`, holds the ones after it. |
| `deadline_missed` | A step was not done by its `deadline`. The run goes on, and may still end well. |

`${request.body}` is the same for all of them:

| Field | |
|---|---|
| `runId`, `workflow` | The run and its workflow's id. `/__blok/api/v1/runs/<runId>` shows the run, step by step. |
| `kind` | `failed`, `stuck` or `deadline_missed`. |
| `step` | The step it failed in. Empty when none is known. |
| `error` | `code`, `message` and `node`. The message is without what `redact` hides. |
| `startedAt`, `at` | When the run started and when it failed (`2026-01-31T12:00:00.000Z`). |
| `attempt` | The try that failed. |
| `count` | How many failures this run speaks for. |

## What is not a failure

- **An answer.** A route that says 404 or refuses a body told its caller. It is a failure from 500 up, or once the caller
  got a 202 and went away. The same goes for an agent's tool.
- **A run somebody stopped** ([`cancelled`](stopping-runs.md)).
- **A failure that a step's `catch` took.** The run went on.

## Good to know

- **A crash loses none.** The failure is written before the run ends. Each one starts the workflow once, whichever replica sees it.
- **Many alike become one.** The first starts the workflow at once. Those of the next minute with the same workflow, step's node and
  error code start it once more, with `count`. So a bank that is down for an hour is 60 messages, not 60,000.
- **An alert never starts an alert.** When a workflow with a `runs` trigger fails, or a run it started does, nobody is told. It is in
  the list of runs, and it is tried again as any durable run.
- **A run and the one that waits for it both fail**, when the first was started with `run/start@1`. Name in `workflows` the
  one you want to hear about.
- **An app that sleeps wakes up to tell.**
