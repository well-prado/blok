# ADR 0061: A stream trigger fed by a message broker

Status: accepted (2026-12-24). Issue: BLOK-264. Builds on the streams of CLOUD-8 ([streams](streams.md)),
ADR 0020 (`ctx.sql`) and ADR 0025 (many requests per worker).

## Context

The catalog can publish to RabbitMQ, Kafka and MQTT, but a workflow could only read from them on a schedule:
a cron that pulls a few messages. That is late, and a run that dies between the pull and its last step loses
what it had acknowledged. What people expect is a workflow that starts for each message, and that a process
killed in the middle neither loses nor skips one.

Two ways to get there were turned down:

- **A trigger per broker in the core.** Three client libraries in Rust today, a fourth at the next request, and
  each would need its own order, retries, dead letters, lag and replay.
- **Acknowledge the broker when the run ends.** A run may wait for days, retry with backoff or outlive a
  deploy. RabbitMQ closes a channel whose message is unacknowledged for 30 minutes, and Kafka commits a
  position, not a message, so one slow run would hold its partition at the broker.

## Decision

### The broker feeds a stream

A `stream` trigger may name a `source`: a node that listens.

```json
"trigger": { "stream": {
  "name": "orders", "group": "billing", "maxAttempts": 5,
  "source": {
    "node": "rabbitmq/listen@1",
    "inputs": { "queue": "orders", "format": "json" },
    "connect": { "rabbitmq": "rabbitmq" }
  }
} }
```

The host appends each message to the stream, and the stream does the rest as it already did: one durable run per
record, in order per partition, retries, `maxAttempts` and `<name>.dead`, `blokctl stream ls|tail|reset`.

**The broker is acknowledged once the message is in the app's database, not once its run ended.** From there on
the message is as safe as any record of a stream: the group's offset passes it only after its run succeeded. The
queue at the broker is therefore short even while runs are slow; what is still to run is the lag that
`blokctl stream ls` shows.

### The node

Its contract declares the effect `stream.source`, and its handler (JavaScript, TypeScript or Python) gets two more
things in `ctx`:

- `await ctx.deliver(messages, cursor?)` stores up to 10,000 messages and the cursor **in one transaction** and
  returns after the commit. Only then may the node acknowledge the broker. It rejects when they were not stored; the
  node must then not acknowledge.
- `ctx.cursor` is the last cursor stored (null at first): where a broker with positions, like Kafka, goes on from.

A message is `{ id, key?, orderBy?, value }`. The workflow reads `value` as `${request.body}`. The `id` is what
removes repeats: an id already in the stream is left out, so it must come from the broker, not from the
delivery. `key` keeps records of one key in one partition.

The host calls the node again whenever it returns or fails, with a backoff of at most a minute after failures. A node
should return by itself every few minutes, which lets the host retire its worker.

`blokctl check` refuses a source whose node lacks the effect, a `stream.source` node used as a step, `${}` in a
source's inputs (there is no run yet to read from), and two sources on one stream.

### One listener

One replica of `serve --workers` listens to each source, under a 20-second lease in `blok_stream_sources`, fenced
like every other lease: a replica that lost it cannot store anything (`source_lost`). After a `kill -9` another one,
or the restarted one, takes over when the lease runs out. A worker whose request was dropped has its calls refused
and is retired after two seconds, so no forgotten consumer keeps taking messages.

### Limits that keep the database healthy

- While a group has 10,000 records still to run, the source waits, and the backlog stays at the broker.
- A stream with a source and no `retention` or `compact` on any of its triggers drops the records every group
  finished more than 7 days ago. Records still to run are never dropped by this rule.
- Another node as the source clears the cursor, which only its writer can read.

## What it promises

| Broker | A message reaches the stream | Why |
|---|---|---|
| Kafka | exactly once | the cursor commits with the messages, and the id is `topicId:partition:offset` |
| RabbitMQ | once with a `messageId`, else at least once | a broker redelivers what was not acknowledged; the id tells the copy |
| MQTT, QoS 1 | at least once | a persistent session redelivers, but MQTT gives a message no lasting id |

From the stream on, a record's run ends once. A step in flight at a crash runs again as in every durable run
(`ctx.stepStarts`, `ctx.stepKey`).

"Exactly once" for ids lasts as long as the record is kept: a copy that arrives after retention removed the
first one is a new record.

## Consequences

- An app with a source has to stay running: nothing outside can wake it for a message at a broker. The runtime profile
  (`.blok/runtime-profile.json`) lists `streamSources` so a platform knows not to let it sleep.
- Each message costs one insert more than reading the broker directly.
- A new broker is a catalog node, not a change in BLOK.
- Go, Rust and the other languages can run the workflow's steps, but not yet a source.

## Addendum: a source that polls says when to call it again (BLOK-472, 2026-12-27)

A feed or a mailbox that is asked every five minutes needs no process in between, but every source kept its app running.

- **A source whose output schema has an integer `nextAt` polls.** It looks once, delivers what is new and returns `{ "nextAt": <unix ms> }`. The host keeps that time
  in `blok_stream_sources.next_at_ms` (host migration 37) and calls it then, in whichever replica. A failure waits as before, at least as long as the error asks.
- **`next_at` of `BLOK_WAKE_URL` counts it**, so an app that a platform put to sleep wakes for the look.
- The runtime profile lists these in `polledSources`, and in `streamSources` only the ones that need the app to stay running. RabbitMQ, Kafka,
  MQTT, NATS and IMAP hold a connection and are of that kind.

## How it was tested

- `crates/blok-triggers/tests/stream_source.rs`: SQLite and Postgres, with Node, Bun and Python handlers: order,
  repeats, a lost lease, a dropped request, a source that waits for its groups.
- `crates/blok-cli/tests/stream_kill_e2e.rs`: `serve --workers` killed twice in the middle, against a small broker.
- By hand, `serve --workers` on Postgres against RabbitMQ 4, Kafka 4.1 and Mosquitto 2 in Docker: 400 messages to
  each while the process took `kill -9` three times. All 1,200 ran, none twice. No managed broker was tried.
