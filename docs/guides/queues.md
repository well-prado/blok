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
| `"trigger": { "cron": { "schedule": "0 3 * * *", "timezone": ".." } }` | Runs on a schedule (five-field cron, or six with seconds, in that time zone). Keep one that runs every few seconds to one commit: it then stores no run for each tick (ADR 0059). |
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
  "name": "signup",
  "description": "Accepts a sign-up and queues its welcome e-mail.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/signup",
      "status": 202,
      "body": { "type": "object", "properties": { "email": { "type": "string" } }, "required": ["email"], "additionalProperties": false }
    }
  },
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
  "name": "send-welcome",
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
  "name": "welcomes",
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
  "name": "nightly",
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

You do not wait until 03:00 to try the cron. Run its workflow by its id, once, now:

```bash guide-test
blokctl run workflows/nightly@1 | grep ana@example.com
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
job is tried again after a wait that grows (2, 4, 8 ... seconds, up to 5
minutes, or longer when the service asked for it), up to the trigger's
`"maxAttempts"` in all, 3 by default. A step may ask for its own number:
`"retries": 8` retries it 8 times, whatever the queue allows, and `"retries": 0`
never. In a queue that runs one job at a time and has no dead letters, the jobs
behind wait for that try, so the order holds. Steps it already finished are not run again. Pass `ctx.stepKey` to an
outside service as the idempotency key, so a retried charge does not charge twice.

When a failure is a normal end, like a provider that refuses an address, take it
as data with `"catch"`, so the job completes instead of going to the dead letters:

```json
[
  { "name": "send", "node": "resend/send-email@1", "inputs": { "to": "${request.body.email}" },
    "catch": { "as": "refused", "codes": ["provider_rejected"] } },
  { "name": "note", "node": "db/write@1", "if": "${refused} != null",
    "inputs": { "query": "sends/refused", "params": { "why": "${refused.message}" } } },
  { "name": "sent", "node": "db/write@1", "if": "${refused} == null",
    "inputs": { "query": "sends/sent", "params": { "id": "${send.id}" } } }
]
```

`${refused}` has `code`, `message`, `node`, `retryAfterMs` and `details`, and is
null when the step succeeded. A passing error is retried first, and without
`codes` every failure of the step is taken. It works in any workflow, but not
inside a `transaction` block, whose failure rolls back.

A job whose run waits (a `wait`, a `run/start@1` with `"wait": true`) leaves its
place to the next one and ends when its run does: `blokctl queue ls` counts it as
running, and it goes to the dead letters only if the run fails for good.

To claim rows and queue a job for each, put both in one `transaction` block:
the jobs are queued only if the claim commits (see the
[database guide](database.md#transactions-in-a-workflow)).

## Schedules your users create

A `cron` trigger is part of the app. When each user has schedules of their own, keep them in a table and let two built-in nodes do
the calendar: `cron/next@1` gives the next time of a cron in a time zone (and refuses a wrong one with a message to show),
and `cron/due@1` takes the due rows and answers which times to fire and when each is due next. The recipe has the
table, the routes and the sweep:

```bash
blokctl add recipe schedules
```

Its sweep claims the due rows, moves them to their next time and queues one job per time in one `transaction` block, so
a server that dies in the middle neither repeats nor skips a time. When clocks change, these nodes run a skipped time an
hour later and a repeated one once; a `cron` trigger follows the wall's clock, as crontab does
(`"clockChange": "wall"` for the same).

A cron, here and in a trigger, has five fields, or six with the second first. Besides `*`, lists, ranges and steps it takes `?`,
`L` for the last day of the month, `5L` for the last Friday and `1#2` for the second Monday.

## Fair queues: many customers on one queue

By default a queue runs jobs in the order they came, so a customer who queues 100,000 jobs holds up everyone behind
them. Say whose job it is and the queue takes turns:

```json
{
  "name": "queued",
  "node": "queue/enqueue@1",
  "inputs": {
    "queue": "runs",
    "group": "${auth.tenantId}",
    "lane": "emails",
    "key": "${request.body.customerId}",
    "payload": "${request.body}"
  }
}
```

`group` is whose job it is, `lane` one of that group's queues and `key` one of the lane's customers. Only `group` is
needed for turns between customers. Jobs of one lane go by `orderAt`, the time they were queued unless you give another.

Limits are set by a step, at any time, and hold from the next claim on over every replica:

```json
{ "name": "cap", "node": "queue/limit@1",
  "inputs": { "queue": "runs", "group": "acme", "total": 50, "each": 10 } }
```

Here `acme` runs at most 50 jobs at once, and each of its lanes 10. Leave `group` out to limit the whole queue (`total`) and
each group (`each`); add `lane`, and `key`, to limit those. `"total": 0` pauses, `null` removes the limit.
`queue/stats@1` counts what waits and runs, `"by": "group"`, `"lane"` or `"key"`.

A workflow of the app runs the jobs when its trigger says so:

```json
"trigger": { "queue": { "name": "runs", "concurrency": 8, "fair": true } }
```

A worker that is not a workflow takes them through routes of yours over these nodes:

| Node | What it does |
|---|---|
| `queue/claim@1` | Takes up to `max` jobs for `worker`, for `leaseMs`. Claim again while `more` is true. |
| `queue/renew@1` | Keeps a job longer. `renewed: false` says that the worker lost it. |
| `queue/complete@1` | Ends the job. `completed: false` when another worker has it now. |
| `queue/release@1` | Gives it back, for later with `delay`. |
| `queue/remove@1` | Takes it out of the queue and names the worker that held it. |

When a worker dies, its lease ends and the next claim hands the job out again with `attempt` one higher. Design and limits:
[ADR 0063](../architecture/adr-0063-fair-queues.md).

## Pitfalls

- **Nothing runs without `--workers`.** `blokctl dev` alone queues jobs but does
  not run them; in production run at least one `blokctl serve --workers`.
- **`dev --workers` takes an edited queue or cron workflow at once.** A job in
  progress finishes on the version it started with, beside the first jobs of the
  new one. A deployed app changes version when it is deployed.
- **Give jobs a stable `id`** built from what they are about (`charge:${item.id}`);
  a random one makes every retry of the queueing step a new job.
- **`concurrency` is per replica.** Two replicas with `"concurrency": 4` run
  up to eight jobs of that queue at once. A limit over all replicas is
  `queue/limit@1` on a [fair queue](#fair-queues-many-customers-on-one-queue).
- **Each cron tick fires once across replicas** (a lease in the database), in the
  time zone you give. Ticks missed while every replica was down fire once when
  one comes back; a cron seen for the first time does not fire for the past. A tick that
  only reads and loses its worker, as when a deploy stops the container, runs once more at once.

## Reference

- [ADR 0022: durable runs](../architecture/adr-0022-durable-runs-v2.md),
  [ADR 0029: retention](../architecture/adr-0029-app-migrations-and-retention.md),
  [trigger system](../history/architecture/trigger-system.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [blok.json reference](../reference/blok-json.md), [versioning](../releases/versioning.md)
