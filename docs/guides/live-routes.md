# Routes that answer as things happen

A route with `live` runs its workflow again each time a channel speaks, and sends what it finds: a
stream (`text/event-stream` or NDJSON), or one answer held back until there is something to say (a long poll).
Use it for a run's progress, a feed or a log. For what people send each other while they are on a page,
use [channels](realtime.md). For one answer that arrives while it is made, a [streamed answer](streamed-answers.md). For background work that starts the same way, use a [channel trigger](channel-triggers.md).

The database stays the source of truth. A message on the channel only says "look again", so a message that
is lost costs a few seconds and no data.

## Example: the steps of a run

```bash guide-test
blokctl init runs --runtimes runtime.nodejs
cd runs
mkdir -p migrations queries/steps workflows/v1/steps/add workflows/v1/steps/stream workflows/v1/steps/poll
```

```sql file=migrations/0001_steps.sql
CREATE TABLE steps (id INTEGER PRIMARY KEY, run TEXT NOT NULL, body TEXT NOT NULL);
```

```sql file=queries/steps/add.sql
INSERT INTO steps (id, run, body) SELECT COALESCE(MAX(id), 0) + 1, :run, :body FROM steps
```

```sql file=queries/steps/after.sql
SELECT id, body AS data FROM steps
WHERE run = :run AND id > CAST(COALESCE(:after, '0') AS INTEGER) ORDER BY id LIMIT 100
```

The write tells the channel in the same transaction, with `realtime/publish@1`. The message leaves when the
transaction commits, and not at all when it rolls back:

```json file=workflows/v1/steps/add/add.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "steps/add",
  "description": "Adds a step to a run and tells who follows it.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/runs/:run/steps",
      "errors": { "invalid_input": 400 },
      "body": { "type": "object", "required": ["text"], "properties": { "text": { "type": "string" } } }
    }
  },
  "steps": [
    {
      "transaction": "write",
      "steps": [
        {
          "name": "added",
          "node": "db/write@1",
          "inputs": {
            "query": "steps/add",
            "params": { "run": "${request.params.run}", "body": "${request.body.text}" }
          }
        },
        {
          "name": "told",
          "node": "realtime/publish@1",
          "inputs": { "channel": "run:${request.params.run}" }
        }
      ]
    }
  ],
  "result": { "ok": true }
}
```

### A stream

The workflow reads from `${request.live.cursor}`: null at first, then the `id` of the last event sent. Its
result is `{ "events": [{ "data", "id"?, "event"? }] }`:

```json file=workflows/v1/steps/stream/stream.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "steps/stream",
  "description": "Streams the steps of a run as they are added.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "GET",
      "path": "/runs/:run/stream",
      "live": { "on": ["run:${request.params.run}"] }
    }
  },
  "steps": [
    {
      "name": "found",
      "node": "db/query@1",
      "inputs": {
        "query": "steps/after",
        "params": { "run": "${request.params.run}", "after": "${request.live.cursor}" }
      }
    }
  ],
  "result": { "events": "${found.rows}" }
}
```

A browser's `EventSource` sends the last `id` back in `Last-Event-ID` when it connects again, and that becomes the first cursor. So
a dropped connection, or the end of the request (`timeout`, 5 minutes), repeats nothing and skips nothing. End the
stream yourself with `"done": true` in the result. A client that takes any clean end as the last of it (some SDKs do) needs
`"cutUnlessDone": true`: the connection is then cut, not closed, at every other end, and that client comes back.
With `"idleSeconds": 60` in the result, the stream ends (cleanly) once it was silent for that long: a client may ask for it in a
header or the query. A look that finds nothing sends nothing, and a stream silent for 15 seconds
gets a comment, so a proxy keeps it open.

The first look can still refuse: a declared error, or a node's `$http` with a status of 300 or more, is an ordinary answer. A
`$http` of 200 (or `response.headers`) sets the headers of the stream.

A test case gets the first look's events, as a list:

```json file=workflows/v1/steps/stream/stream.test.json
{
  "cases": [
    {
      "name": "only the steps after the client's last",
      "setup": [{ "sql": "INSERT INTO steps VALUES (1, 'r1', 'one'), (2, 'r1', 'two'), (3, 'r2', 'other')" }],
      "request": { "path": "/runs/r1/stream", "headers": { "last-event-id": "1" } },
      "expect": { "status": 200, "body": [{ "id": "2", "data": "two" }] }
    }
  ]
}
```

### A long poll

With `"as": "answer"` the route sends one ordinary answer. While `response.wait` is true, it holds the answer back
and looks again. At the end of `timeout` (25 seconds) it answers what the last look found:

```json file=workflows/v1/steps/poll/poll.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "steps/poll",
  "description": "The steps after one, waiting for the next when there is none.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "GET",
      "path": "/runs/:run/steps",
      "live": { "on": ["run:${request.params.run}"], "as": "answer" }
    }
  },
  "steps": [
    {
      "name": "found",
      "node": "db/query@1",
      "inputs": {
        "query": "steps/after",
        "params": { "run": "${request.params.run}", "after": "${request.query.after}" }
      }
    }
  ],
  "result": "${found.rows}",
  "response": {
    "wait": "${request.query.live} == \"true\" && ${found.rows.0} == null",
    "headers": { "x-timed-out": "${request.live.last}" }
  }
}
```

`response.status` and `response.headers` are read from the same look, so an answer can carry its own status and a new cursor.

```bash guide-test
blokctl check
blokctl test workflows/v1/steps
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

add() { curl -fsS -H 'content-type: application/json' -d "{\"text\":\"$1\"}" http://127.0.0.1:3000/runs/r1/steps; }
add one
curl -sN http://127.0.0.1:3000/runs/r1/stream > seen.txt &
reader=$!
curl -fsS 'http://127.0.0.1:3000/runs/r1/steps?after=1&live=true' > polled.json &
poll=$!
sleep 1
add two
wait $poll
jq -e '.[0].data == "two"' polled.json
sleep 1
kill $reader
grep -c '^data: ' seen.txt | grep -qx 2
kill %1
```

## What the workflow may do

It runs again and again, so its steps only read the app's own data: effects `db.read`, `kv.read` and `db.touch`. `blokctl
check` refuses the others, and a `wait`. To mark something, like "someone follows this run", use `db/touch@1`
with `"if": "${request.live.look} == 1"`: `look` counts from 1 in each request, and `last` is true on the look
made because the time is up.

Waiting holds no database connection, no worker and no run, only the socket. A look starts at most 20 times a second
however often the channel speaks, and a client that leaves ends the wait and any look under way.

| `live` | |
|---|---|
| `on` | The channels, templates over `request`, `auth` and the output of the route's [access rule](../architecture/adr-0060-access-rules-on-the-route.md) (`env:${access.id}`). Each begins with fixed text. |
| `as` | `sse` (when absent), `ndjson` or `answer`. |
| `cursor` | Where a client that sends no `Last-Event-ID` starts: `${request.query.after}`. It reads what `on` reads. |
| `every` | Looks again after this long with no message (15 seconds). |
| `timeout` | How long one request lasts (5 minutes; 25 seconds for `answer`; at most 1 hour). |
| `cutUnlessDone` | Cuts a stream that ends before the result said `done`. |

## Tell the channel

- `realtime/publish@1`, with `channel` or `channels`, alone or in a `transaction` block.
- `ctx.kv.publish(channel, payload)` in a handler, at once and outside any transaction.
- On Postgres, plain SQL in a trigger, a function or a `ctx.sql` list. `m` is the payload, and may be null:

```sql
SELECT pg_notify('blok_kv', 'p * {"c":"run:r1","m":null}')
```

Every replica hears them on Postgres.

## Pitfalls

- **Order your cursor by commit, not by insert.** On Postgres, two transactions can take ids 7 and 8 and commit 8 first. A
  reader that saw 8 never asks for 7. Take the number under a lock the writers share (a row per run,
  updated in the same transaction), or read again from a little before the cursor.
- **A notice in each commit costs throughput.** Postgres makes commits that notify wait for each other. In one engine, a
  notice per change took it from about 1,600 to 840 runs a second with 16 connections. When most changes have
  no reader, keep a table of what is followed (a `db/touch@1` in the live route, before it reads) and tell only those.
- **The route's channels are the app's own.** Nobody can join, read or publish to a channel that `live.on` names through
  `/__blok/realtime`, unless blok.json `realtime.authorize` has a rule for it. `user:` and `tenant:` channels stay their
  owner's. Who may call the route is the trigger's `auth`, as for any route.
- **A sign-in that expires ends the stream** at that moment, and the client connects again with a new token. One that
  `jwt/revoke@1` ended gets nothing more: the stream ends at its next look, and a long poll answers 401.
- **Give each event an `id`**, or a `cursor` next to `events`. Without them a client that comes back starts over.
- **`stream/read@1` reads a [stream](queues.md)'s records after a cursor** without a consumer group, for a page that follows it.
  Records moved to segment files are not among them.
