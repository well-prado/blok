# ADR 0062: A body read line by line, and bodies that are not text

Status: accepted (2026-12-24). Issue: BLOK-273. Builds on ADR 0035 (a workflow run by another) and ADR 0059
(runs whose one change is one commit).

## Context

An http route reads its whole body into memory, at most 10 MiB, and hands it to the run as JSON or text. Two
kinds of client need something else. A batch API sends thousands of items as NDJSON in one long request, and
an OTLP exporter sends protobuf, which is not text.

## Decision

### `lines`: the trigger names the workflow that takes them

```json
"http": {
  "method": "POST", "path": "/batches/:id/items",
  "lines": { "run": "workflows/batches/items@1", "batch": 100, "maxLineBytes": 3145728 }
}
```

The host reads the body as it arrives and runs `run` once per batch of lines, one batch after the other. It
reads on only when that run ended. The sender is held back by TCP, and the process holds at most one batch
(4 MiB, or `batch` lines), one unfinished line and what the socket buffered. After the last byte the route's own
workflow runs, with what was taken as its body: `{ lines, tooLarge, batches, totals }`.

- **Each batch is an ordinary run.** It has the request's params, query, headers and `${auth}`. A batch that
  is one insert commits once with no journal (ADR 0059). Nothing new exists for retries, traces or limits.
- **The route's workflow is the seal.** It runs only for a body that came whole. A sender that dies, a line
  that is not JSON or a batch that fails ends the request before it.
- **Batches already taken stay.** Undoing them would mean holding the whole body, or a transaction as long as
  the upload. So a sender that tries again sends lines the app already has, perhaps cut in other batches, and `run`
  must take a line twice without harm: a unique key and `ON CONFLICT DO NOTHING`.
- **A line that is too long is told, not fatal.** `run` gets its number, size and first 512 bytes in place of
  its value, so one bad item fails alone.
- **A quiet sender does not hold its lines.** A second after the first of them came (`linger`), the pending lines run,
  whether or not more keep coming. After a minute with no bytes (`idle`) the request ends with 408.

Who may call is decided before the first byte is read: `auth`, `rateLimit` and `query` work as on any route.
`signature`, `idempotency` and a `body` schema need the whole body, so `blokctl check` refuses them beside `lines`.

### `${request.rawBase64}` and `maxBodyBytes`

`${request.rawBase64}` is the body's exact bytes in base64, for any body. Like `rawBody`, it enters the run only when the
workflow reads it, and observers see it redacted. `maxBodyBytes` sets a route's own limit, checked against `Content-Length`
and then against the bytes. A body over it answers 413 `payload_too_large` as JSON; before, a body over 10 MiB got plain text.

## Alternatives

- **`each` over a lazy list inside one run.** The journal would have to store every line to replay the run, which is
  the memory and disk this avoids.
- **A stream handed to a handler.** Thirteen languages would each need a second protocol on the worker's pipe,
  and a crash would leave no record of what was taken.

## Limits

- Each batch waits for the one before it. A larger `batch` is the way to go faster.
- An adapter that receives the body whole (the Node.js and Python embeddings) cuts it in the same batches,
  without the memory gain.
