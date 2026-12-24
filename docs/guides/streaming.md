# Long and binary bodies

A route reads its body whole, up to 10 MiB, before its workflow runs. This guide is for the other two
cases: a body of any length sent line by line (NDJSON), and a body that is not text.

## Example: a batch of any size

The trigger's `lines` names a workflow that takes the lines while they arrive, some at a time. The
route's own workflow runs once, after the last line.

```bash guide-test
blokctl init batches --runtimes runtime.nodejs
cd batches
mkdir -p migrations queries/batches workflows/v1/batches/items workflows/v1/batches/send
```

```sql file=migrations/0001_batches.sql
CREATE TABLE batch_items (batch_id TEXT NOT NULL, item INTEGER NOT NULL, value TEXT,
    error TEXT, PRIMARY KEY (batch_id, item));
```

```sql file=queries/batches/add.sql
INSERT INTO batch_items (batch_id, item, value, error) VALUES (:batch, :item, :value, :error)
ON CONFLICT (batch_id, item) DO NOTHING
```

```sql file=queries/batches/count.sql
SELECT COUNT(*) AS items FROM batch_items WHERE batch_id = :batch
```

`workflows/batches/items@1` gets each batch as `${request.body.lines}`, with the request's params,
headers and `${auth}`. Each entry is `{ "index", "value" }`. A line over `maxLineBytes` has a null `value`, and `"error"`,
`"bytes"` (its size) and `"head"` (its first 512 bytes):

```json file=workflows/v1/batches/items/items.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "batches/items",
  "description": "Keeps some lines of a batch.",
  "version": "1.0.0",
  "steps": [
    {
      "transaction": "keep",
      "steps": [
        {
          "name": "added",
          "node": "db/write@1",
          "each": "${request.body.lines}",
          "inputs": {
            "query": "batches/add",
            "params": {
              "batch": "${request.params.id}",
              "item": "${item.index}",
              "value": "${item.value}",
              "error": "${item.error}"
            }
          }
        }
      ]
    }
  ],
  "result": {}
}
```

```json file=workflows/v1/batches/send/send.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "batches/send",
  "description": "Takes the items of a batch as NDJSON.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/batches/:id/items",
      "lines": { "run": "workflows/batches/items@1", "batch": 100, "maxLineBytes": 1000 }
    }
  },
  "steps": [
    {
      "name": "kept",
      "node": "db/query@1",
      "inputs": { "query": "batches/count", "params": { "batch": "${request.params.id}" } }
    }
  ],
  "result": { "sent": "${request.body.lines}", "kept": "${kept.rows.0.items}" }
}
```

Its test sends the lines with `"lines"` in place of `"body"` (and `"rawBase64"` sends exact bytes):

```json file=workflows/v1/batches/send/send.test.json
{
  "cases": [
    {
      "name": "a line sent twice is kept once",
      "setup": [{ "sql": "INSERT INTO batch_items (batch_id, item, value) VALUES ('b1', 0, '{}')" }],
      "request": { "path": "/batches/b1/items", "lines": [{ "task": "resize" }, { "task": "email" }] },
      "expect": { "status": 200, "body": { "sent": 2, "kept": 2 } }
    },
    {
      "name": "a line that is not JSON closes nothing",
      "request": { "path": "/batches/b1/items", "rawBase64": "e29vcHN9", "headers": { "content-type": "application/x-ndjson" } },
      "expect": { "status": 400, "body": { "error": "invalid_request" } }
    }
  ]
}
```

```bash guide-test
blokctl check
blokctl test workflows/v1/batches/send
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
seq 1 2500 | jq -c '{task: "resize-\(.)"}' > items.ndjson
curl -fsS -T items.ndjson -X POST -H 'content-type: application/x-ndjson' \
  http://127.0.0.1:3000/batches/b2/items | jq -e '.sent == 2500 and .kept == 2500'
head -c 2000 /dev/zero | tr '\0' x > long.ndjson
curl -fsS -T long.ndjson -X POST -H 'content-type: application/x-ndjson' \
  http://127.0.0.1:3000/batches/b3/items | jq -e '.sent == 1 and .kept == 1'
kill %1
```

## What to know

- **Take a line twice without harm.** Batches already taken stay when the sender breaks off or a later batch
  fails, and the sender sends everything again. A unique key and `ON CONFLICT DO NOTHING` is enough.
- **The route's workflow runs only for a body that came whole.** Do there what closes the batch.
- **`${request.body}` in the route's workflow** is `{ lines, tooLarge, batches, totals }`. `totals` adds up the whole
  numbers each batch's workflow answered with: `{ "accepted": 90 }` ten times is `${request.body.totals.accepted}` = 900.
- **The sender waits for you.** The next bytes are read after the batch's run ended, so memory stays flat.
- **A batch leaves after `linger`** (1 second) from its first line, full or not, so an answer sent word by word wants `"linger":
  "50ms"`. A sender may be quiet for `idle` (1 minute), and a model that thinks for longer wants `"idle": "15m"`.
- **`${request.body.lines.0.index}` is where a batch begins** in the body, for an upload that resumes.
- `auth`, `rateLimit` and `query` are checked before the first line. `signature`, `idempotency` and a `body` schema
  need the whole body, and `blokctl check` refuses them beside `lines`.
- `"maxBodyBytes"` limits the whole body: over it the answer is 413 `payload_too_large`. Without it a route with `lines`
  has no limit, so set one on a public route.

| Answer | When |
|---|---|
| 415 `unsupported_media_type` | The content type is not `application/x-ndjson`, `application/ndjson`, `application/jsonl` or one of `lines.contentTypes`. |
| 400 `invalid_request` | A line is not JSON (the message has its number), or the body broke off. |
| 408 `request_timeout` | No bytes came for `idle`. |
| 503 `lines_not_taken` | A batch failed with an error that passes by itself. Send the body again. |
| the batch workflow's error | With the status the route's `errors` gives it. |

## An answer that is not text

A route answers with bytes through `$http`: `"result": { "$http": { "status": 200, "headers": { "content-type": "application/protobuf" },
"rawBase64": "${made.bytes}" } }`. Text that is not base64 answers 500 `invalid_output`. `rawText` does the same for a text.

## A body in gzip

A body sent with `Content-Encoding: gzip` is expanded as it arrives, on every route: the workflow, `lines`, a signature and
`maxBodyBytes` all see the body itself.

## A body that is not text

`${request.rawBase64}` is the body's exact bytes in base64, up to `maxBodyBytes` (10 MiB at most). Give it to a node
that decodes it: an image, a protobuf message, a zip. For a file a user uploads, prefer a signed upload URL
([Storage](storage.md)): the file then never passes through your app.

## Reference

- [Requests that talk both ways](two-way-requests.md), for a client that waits for the answer to each message
- [Workflow reference](../reference/workflow.md), `trigger.http.lines`
- [ADR 0062: a body read line by line](../architecture/adr-0062-a-body-read-line-by-line.md)
