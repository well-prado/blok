# Queues, background jobs and crons

Work that should not hold up a request (sending an e-mail, charging a card,
calling a slow API) goes on a queue. A workflow puts a job on a named queue; a
second workflow, triggered by that queue, runs each job as a durable run that is
retried with backoff when it fails. A cron trigger runs a workflow on a
schedule. Jobs live in the project database, so every replica of the app shares
them and no broker is needed.

## Pieces

| Piece | What it does |
|---|---|
| `queue/enqueue@1` (built in) | Queues a job from any workflow step: `{ "queue", "payload", "id"?, "delay"?, "runAt"? }`. A job id already queued is not queued again. |
| `"trigger": { "queue": { "name": "..", "concurrency": 2 } }` | Runs one job per run; the payload is `${request.body}`. |
| `"trigger": { "cron": { "schedule": "0 3 * * *", "timezone": ".." } }` | Runs on a schedule (five-field cron, in that time zone). |
| `@blok/queue` (block) | `POST /queues/:queue/jobs`, an admin route that queues a job from outside the app. |
| `blokctl dev --workers`, `blokctl serve --workers` | Runs queued jobs, crons and durable retries. Without `--workers`, jobs wait. |

## Example: queue a welcome e-mail on sign-up

```bash guide-test
blokctl init jobs --runtimes runtime.nodejs
cd jobs
blokctl migrate new welcomes
```

```sql file=migrations/0001_welcomes.sql
CREATE TABLE welcomes (
  email TEXT PRIMARY KEY,
  sent_at TEXT NOT NULL
);
```

```sql file=queries/welcomes/record.sql
INSERT INTO welcomes (email, sent_at) VALUES (:email, CAST(CURRENT_TIMESTAMP AS TEXT))
ON CONFLICT (email) DO NOTHING
```

```sql file=queries/welcomes/list.sql
SELECT email FROM welcomes ORDER BY email
```

The sign-up route only queues the job and answers at once. The job id
`welcome:<email>` makes a second sign-up with the same e-mail a no-op:

```json file=workflows/v1/signup/signup.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Signup",
  "description": "Accepts a sign-up and queues its welcome e-mail.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/signup", "status": 202 } },
  "steps": [
    {
      "name": "queued",
      "node": "queue/enqueue@1",
      "inputs": {
        "queue": "welcome",
        "id": "welcome:${request.body.email}",
        "payload": { "email": "${request.body.email}" }
      }
    }
  ],
  "result": { "queued": true }
}
```

The worker side is a workflow whose trigger is the queue. Here it records the
welcome; a real app would also send the e-mail with `@blok/mail` (see the
[mail guide](mail.md)):

```json file=workflows/v1/send-welcome/send-welcome.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "SendWelcome",
  "description": "Runs one job of the welcome queue.",
  "version": "1.0.0",
  "trigger": { "queue": { "name": "welcome", "concurrency": 2 } },
  "steps": [
    {
      "name": "record",
      "node": "db/write@1",
      "inputs": { "query": "welcomes/record", "params": { "email": "${request.body.email}" } }
    }
  ]
}
```

A route to see the result, and a nightly cron:

```json file=workflows/v1/welcomes/welcomes.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Welcomes",
  "description": "Lists the welcomes sent.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/welcomes" } },
  "steps": [{ "name": "list", "node": "db/query@1", "inputs": { "query": "welcomes/list" } }],
  "result": "${list.rows}"
}
```

```json file=workflows/v1/nightly/nightly.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Nightly",
  "description": "Counts the welcomes every night at 03:00, São Paulo time.",
  "version": "1.0.0",
  "trigger": { "cron": { "schedule": "0 3 * * *", "timezone": "America/Sao_Paulo" } },
  "steps": [{ "name": "count", "node": "db/query@1", "inputs": { "query": "welcomes/list" } }]
}
```

Run it with `--workers`, sign up twice, and wait for the job:

```bash guide-test
blokctl check
blokctl dev --workers --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

for i in 1 2; do
  curl -s -X POST http://127.0.0.1:3000/signup -H 'content-type: application/json' \
    -d '{"email": "ana@example.com"}'
done

for i in $(seq 1 40); do
  WELCOMES=$(curl -s http://127.0.0.1:3000/welcomes)
  [ "$WELCOMES" != "[]" ] && break
  sleep 0.5
done
test "$WELCOMES" = '[{"email":"ana@example.com"}]'
```

## Queueing from outside: `@blok/queue`

To let another system (or an admin) queue jobs over HTTP, add the block. It adds
`POST /queues/:queue/jobs`, which needs an `admin` role and an
`Idempotency-Key` header, so a retried request queues once:

```bash guide-test
blokctl add block @blok/queue --db sql
blokctl check
sleep 1   # dev reloads the new workflow
curl -s -X POST http://127.0.0.1:3000/queues/welcome/jobs \
  -H 'authorization: Bearer dev:admin' -H 'Idempotency-Key: job-1' \
  -H 'content-type: application/json' -d '{"email": "bob@example.com"}' | grep jobId

for i in $(seq 1 40); do
  curl -s http://127.0.0.1:3000/welcomes | grep -q bob@example.com && break
  sleep 0.5
done
curl -s http://127.0.0.1:3000/welcomes | grep bob@example.com
kill %1
```

## Retries and failures

A job is one durable run (`job:<id>`). When a step fails with a retryable error
(a timeout, a dependency outage, or a code its node lists in `"retryable"`), the
run is retried with backoff (2, 4, 8 ... seconds), up to the node contract's
`retries` + 1 attempts, 5 by default. Steps it already finished are not run
again. Pass `ctx.stepKey` to an outside service as the idempotency key, so a
retried charge does not charge twice.

To claim rows and queue a job for each, put both in one `transaction` block:
the jobs are queued only if the claim commits (see the
[database guide](database.md#transactions-in-a-workflow)).

## Pitfalls

- **Nothing runs without `--workers`.** `blokctl dev` alone queues jobs but does
  not run them; in production run at least one `blokctl serve --workers`.
- **Restart `dev --workers` after editing a queue or cron workflow.** Routes
  reload on their own; the workers pick up a changed trigger at start.
- **Give jobs a stable `id`** built from what they are about (`charge:${item.id}`);
  a random one makes every retry of the queueing step a new job.
- **`concurrency` is per replica.** Two replicas with `"concurrency": 4` run
  up to eight jobs of that queue at once.
- **Each cron tick fires once across replicas** (a lease in the database), in the
  time zone you give. Ticks missed while every replica was down fire once when
  one comes back; a cron seen for the first time does not fire for the past.

## Reference

- [ADR 0022: durable runs](../architecture/adr-0022-durable-runs-v2.md),
  [ADR 0029: retention](../architecture/adr-0029-app-migrations-and-retention.md),
  [trigger system](../history/architecture/trigger-system.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [blok.json reference](../reference/blok-json.md), [versioning](../releases/versioning.md)
