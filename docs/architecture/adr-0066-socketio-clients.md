# ADR 0066: Socket.IO for clients that speak nothing else

Status: accepted (2026-12-24). Issue: BLOK-274.

## Context

An app that keeps another server's API keeps its clients too, and some of them wait on Socket.IO: the official Trigger.dev CLI
subscribes to its runs on the namespace `/dev-worker` and reads each run again only when told, or every 5 seconds. Measured with
that CLI unmodified, a parent task heard its child had ended after 0.2 s on the original server and after 3.8 s on ours, which had
no Socket.IO to tell it.

BLOK has rooms (`/__blok/realtime`) with a protocol of its own, and [live routes](adr-0064-live-routes.md) for plain HTTP. Neither is
what such a client speaks, and a route or a node cannot hold a WebSocket.

## Decision

blok.json `"realtime": { "socketio": { "path"?, "namespaces": { "/dev-worker": { "connect", "headers"?, "channels", "on"? } } } }`.

- **Two kinds of node, both of which only read.** `connect` gets `{ namespace, headers, auth }` (and `ip` when the namespace sets `"ip": true`, BLOK-354) and returns
  `{ session?, join?, expiresAt? }`, or refuses with an error it declares. An event's node gets
  `{ namespace, event, args, session }` and returns `{ join?, leave?, ack? }`. They run as a channel rule does: outside any run,
  with no journal and no trace.
- **What the app says goes through channels**, the ones `realtime/publish@1`, `ctx.kv.publish` and `pg_notify` already write to, so it
  leaves with the commit and reaches every replica. A message `{ "event", "args" }` is that event; any other is `message`.
- **`channels` lists how those channels begin.** A node cannot join a client to another one, and `/__blok/realtime` closes them, as it
  does a live route's: otherwise any signed-in caller could read a run's channel there, or publish to it.
- **A client's events are answered in the order it sent them**, up to 32 at a time, so an unsubscribe never loses to the subscribe
  before it.
- **A refusal and a failure differ.** A client refused gets `connect_error` and does not try again by itself. One whose node could not
  answer has its connection closed, and comes back with the client's own backoff.

## Limits

- WebSocket only. Long polling needs every request of a client to reach the replica that holds it, which BLOK does not promise.
- No binary packets, no connection state recovery, no request from the server that waits for the client's answer.
- 64 KiB per message from a client and 1,000 channels per connection, unless the namespace sets `maxChannels` (BLOK-315).
- No presence: a Socket.IO client is not listed in a channel. Its going is heard by the `disconnect` node (addendum below).

## Alternatives

- **The `socket.io` package in a sidecar.** A second process with a port, a login and a way to every replica of its own.
- **A Rust crate (`socketioxide`).** It brings long polling and binary packets, which we would have to turn off, and its own rooms beside
  ours. The part we need is small: six packet types and a heartbeat.

## Addendum: a token in the client's `query` (BLOK-365)

Some clients we cannot change, such as `@novu/js`, sign in with `io(url, { query: { token } })`. A namespace names the parameters its
`connect` node gets (`"query": ["token"]`), so nothing else of the address reaches the node, and may bind that node's connections
(`"connect": { "node", "connect" }`), as `auth.verify` does, so it can check a signed token. The event nodes still bind none.

## Addendum: hearing a client go (BLOK-373)

An app that shows who is on line (Novu keeps `isOnline` and `lastOnlineAt`) could not: nothing ran when a socket closed. A namespace may
name a `disconnect` node, called with `{ namespace, session, others }`.

- **The end of a server is the end of its connections.** A callback in the process that held the socket never runs after a `kill -9`. So a
  namespace with `disconnect` writes one row per connection (`blok_sockets`), and each process keeps one row of its own fresh every 10 s
  (`blok_socket_hosts`, good for 30 s): one write per process, not per connection. The others take the rows of a process whose own is old.
- **At least once.** A row is closed first, then the node is told, then the row goes. The node therefore writes what may be repeated
  (`db.touch`, `kv`), and `db` is refused by `blokctl check`.
- **`others` counts the session's other open connections**, after the row was closed: of two tabs closed at once, one at least hears 0.
- A process that cannot reach the database for 30 s counts as gone, and its clients are told of while they are still there.
