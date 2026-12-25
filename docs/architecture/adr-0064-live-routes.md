# ADR 0064: Routes that answer as things happen

Status: accepted (2026-12-24). Issues: BLOK-269, BLOK-293. Builds on ADR 0050 (key-value store and `publish`) and
ADR 0059 (runs without a journal).

## Context

A workflow answers once. A client that follows something (a run, a feed, a task's output) had two ways: a
realtime channel, which has no history and no access rule per row, or asking again and again. Clients of other
systems expect a protocol of their own over http: Server-Sent Events with `Last-Event-ID`, or a long poll with
the server's own headers.

## Decision

`"live": { "on": ["run:${request.params.id}"], "as": "sse" | "ndjson" | "answer", "cursor"?, "every"?, "timeout"? }`
on an http trigger. The host runs the route's workflow, and runs it again when one of the channels speaks or `every`
has passed. What a run finds is sent on.

- **A message is a hint, and the database is the truth.** Nothing of the message reaches the client. So a lost
  message only delays, the route's access rules hold for all that is sent, and any writer can wake it: a node, a handler or plain SQL.
- **Subscribe, then look.** The host listens before the first look, so a change between a look and
  the wait is heard.
- **The workflow only reads** (`db.read`, `kv.read`, `db.touch`), which `check` enforces through called workflows. Each
  look is a plain run with no journal, and nothing is held between two looks.
- **The cursor is the client's.** `${request.live.cursor}` starts from `Last-Event-ID` or `live.cursor` and moves with
  the events sent. A server that dies loses no state, and any replica can go on.
- **A look that moved the cursor is followed by another at once.** A query's `LIMIT` is then a page, not a loss.
  A result that repeats itself with the same cursor waits, so a state can be sent as well as a log.
- **`answer` is an ordinary answer held back** while `response.wait` is true. `response.status` is a template there,
  since a protocol of someone else's may need 200, 204 or 409 by what was found.
- **At most 20 looks a second per request**, whatever the channel does.
- **It ends** at `timeout`, at `"done": true`, when it was silent for the result's `"idleSeconds"`, when the token expires, when the client leaves and at SIGTERM. At SIGTERM a
  long poll gets its answer and a stream closes cleanly. `cutUnlessDone` breaks the connection at every end but `done`, which
  is how HTTP says that a body is not whole. Some clients take a clean end as the end of the data.

### `realtime/publish@1`

It sends to channels inside the run's transaction: on Postgres with `pg_notify` on the same connection, which delivers at
commit and drops at rollback. SQLite, one process, keeps the messages until the commit. Its effect is `db`.

### `db/touch@1`

`db/write@1` with the effect `db.touch`: the author says the write may be lost or repeated. A live route can mark
what is followed, and a cron that sweeps every second writes no journal.

### The channels are kept for the app

A channel `live.on` names is closed to `/__blok/realtime` unless `realtime.authorize` has a rule for it. Its names tell what
exists and when it changes, and a stranger who publishes could make every reader look. The name must begin
with fixed text, which is what tells it from the open ones.

## Alternatives

- **Pass the message on.** Faster by a query, but a lost message is lost data, and access would be decided at
  publish time for all readers at once.
- **A handler that writes to the socket.** Thirteen languages would need a streaming protocol, and each open client would
  hold a worker.
- **Read the write-ahead log**, as Electric does. It needs a replication slot, which many hosted databases refuse and
  which fills the disk when its reader stops.

## Limits

- One look per reader per change. A thousand readers of one channel are a thousand small queries.
- An adapter without the hub (the Node.js and Python embeddings) answers with the first look.

## Addendum: a channel named by the access rule (BLOK-349)

A route opened by names (`/orgs/:org/projects/:project/runs`) knows the id its channel carries only after its access rule
(ADR 0060) ran. `live.on` and `live.cursor` may read `${access.<field>}`. The request then calls the rule's node once before it
listens, with the workflow's own inputs, and again in each look as before: listening after the first look would miss what
changed in between. A caller the rule refuses gets its error and hears nothing. Routes that do not read `access` make no such
call.
