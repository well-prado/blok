# ADR 0067: Requests that talk both ways

Status: accepted (2026-12-24). Issue: BLOK-319. Builds on ADR 0062 (a body read line by line).

## Context

The official Trigger.dev SDK writes a chat session's output through S2's `s2s` protocol: one HTTP/2 POST that stays open, a message
with its length in front per batch, and a confirmation the client waits for before it closes. `lines` (ADR 0062) reads such a body
while it arrives, but answers only at its end. gRPC and Connect frame their messages the same way.

## Decision

`trigger.http.frames`: `{ run, prefix: { skip?, bytes }, contentTypes, contentType?, maxFrameBytes?, idle? }`.

- **Each message is an ordinary run** of `run`, with the request's params, query, headers and `${auth}`, one after the other. Its result
  `{ frame?, end? }` goes back at once. The next message is read only then, so the sender is held back by the connection.
- **The host knows the length and nothing else.** Flags, compression and protobuf belong to the app: the frame it gets and gives is the
  message in base64 without its length.
- **The response starts with the first answer.** Until then a failure is an ordinary HTTP error. Afterwards a failure resets the
  stream, since a clean end tells the client that all was taken.
- **Chosen by content type.** The same path often takes a plain JSON request too, which stays an ordinary run of the route's workflow.
- **`serve` and `dev` speak HTTP/2 without TLS** (prior knowledge) beside HTTP/1.1 on the same port. Behind `blokctl edge` the client speaks
  HTTP/2 to the edge, and the edge HTTP/1.1 to the app, streaming both ways.

## Limits

- One message at a time per request. A client that wants more opens more requests.
- A message is at most 8 MiB, which in base64 fits the worker protocol's line.
- No message without one from the client first: a route that speaks by itself is `live` (ADR 0064).
- No HTTP trailers, so no gRPC status: this serves gRPC's framing, not gRPC clients.
- A run whose client left is given up on, as on any route.

## Alternatives

- **A handler that holds the connection.** Every language's worker would need a protocol for it, and a crash would leave no record.
- **`lines` with an answer per batch.** Its batches are cut by size and time, and its messages are JSON.
