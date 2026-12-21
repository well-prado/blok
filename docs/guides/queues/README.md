# Queues and background jobs

A job is a run of a workflow whose trigger is a queue. It is queued through the project database,
so it commits or rolls back with the rest of your writes, and it runs under
`blokctl serve --workers` (or `blokctl dev --workers` while you build).

The [example](example/): `POST /signups` stores a signup and queues its welcome job in one
`transaction` block; the `send-welcome` workflow takes the job, renders `templates/welcome.txt`
and marks the signup welcomed.

## Queue a job: `queue/enqueue@1`

```json
{
  "transaction": "signup",
  "steps": [
    { "name": "saved", "node": "db/write@1", "inputs": { "query": "signups/add", "params": { "email": "${request.body.email}" }, "expect": 1 } },
    { "name": "job", "node": "queue/enqueue@1",
      "inputs": { "queue": "welcome", "payload": { "email": "${request.body.email}" }, "id": "welcome:${request.body.email}" } }
  ]
}
```

- `payload` is what the job's run reads as `${request.body}`.
- `id` makes queuing idempotent: an id already queued is not queued again (`enqueued: false`).
  Without one, it defaults to the calling step, so a replay of that step never queues twice.
- `delay` (`"3d"`, `"15m"`) or `runAt` (RFC 3339) hold the job until then.
- Inside a `transaction` block, the job exists only if the block commits. A job queued outside
  one is queued even when a later step fails.

## Take jobs: a `queue` trigger

```json
{
  "name": "send-welcome",
  "trigger": { "queue": { "name": "welcome", "concurrency": 2 } },
  "steps": [ ... "${request.body.email}" ... ]
}
```

- `concurrency` is how many jobs of this queue run at once per replica (1 when unset). Each queue
  and each cron runs on its own, so a slow one holds only itself.
- A job is one durable run (`job:<id>`): a retryable error (a timeout, a rate limit, an error the
  node lists in `"retryable"`) retries it with backoff, skipping the steps it finished, up to the
  failing node's `retries` + 1 attempts (5 when unset).
- Restart `blokctl dev --workers` after editing a queue or cron workflow.

## Run it

```bash
cd docs/guides/queues/example
blokctl check && blokctl dev --workers
curl -X POST localhost:3000/signups -H 'content-type: application/json' -d '{"email":"ada@example.com"}'
curl localhost:3000/signups/ada@example.com      # welcomed: 1 once the job ran
```

Studio (`/__blok`) shows each job's run and its steps.

## More

- Many due rows, a job each: claim them with `db/write@1` (`RETURNING id`) and queue with
  `queue/enqueue@1` `"each": "${due.rows}"`, `"id": "charge:${item.id}"`, both in one
  `transaction` block. `db/claim@1` is the ready-made claim.
- Scheduled work: `"trigger": { "cron": { "schedule": "0 3 * * *", "timezone": "America/Sao_Paulo" } }`.
- Waiting inside a run (for a signal, or for a time) is a `wait` entry, not a queue
  ([ADR 0022](../../architecture/adr-0022-durable-runs-v2.md)).
- `@blok/queue` (`blokctl add block @blok/queue --db sql`) adds an HTTP route to queue jobs from
  outside the app.
