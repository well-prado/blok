# File uploads and storage

Files (avatars, invoices, exports) do not belong in the database or on the
server's disk: a container's disk disappears on redeploy and replicas do not
share it. They go to object storage (S3, Cloudflare R2, or anything that speaks
to signed URLs). The usual pattern is a **presigned upload**: the app checks who
may upload what, answers a short-lived signed URL, and the browser sends the
file straight to storage, so the bytes never pass through your app.

`@blok/storage` is that first half: a node and a route that validate an object
key and sign an upload URL for it.

## Commands and files

```bash
blokctl add block @blok/storage --db s3      # or --db r2, --db local
blokctl connection add s3 --name storage --field secret=<signing key> --field endpoint=https://<bucket host>
```

| Path | What it is |
|---|---|
| `nodes/v1/storage/presign/` | `storage/presign-upload@1`: `{ key, contentType }` in, `{ uploadUrl, expiresInSec }` out, with its test file. |
| `workflows/v1/storage/upload/upload.json` | `POST /storage/presign`, for signed-in users. |
| `blocks/storage.block.json` | What was ejected, for `blokctl upgrade`. |

The node refuses keys that start with `/`, contain `..` or a NUL byte, so a
caller cannot write outside the folder you give it. The URL is valid for 15
minutes.

## Example: avatar uploads

```bash guide-test
blokctl init photos --runtimes runtime.nodejs
cd photos
blokctl add block @blok/storage --db local
blokctl connection add local --name storage \
  --field secret=dev-signing-key --field endpoint=https://files.example.com/uploads
```

The block's route lets a user name any key. In your app, build the key from who
is asking instead, so one user cannot overwrite another's file:

```json file=workflows/v1/avatar-upload/avatar-upload.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "avatar-upload",
  "description": "Signs an upload URL for the caller's own avatar.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/me/avatar",
      "auth": { "mode": "required" },
      "body": {
        "type": "object",
        "properties": { "contentType": { "type": "string", "enum": ["image/png", "image/jpeg"] } },
        "required": ["contentType"],
        "additionalProperties": false
      },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "upload",
      "node": "storage/presign-upload@1",
      "inputs": { "key": "avatars/${auth.subject}", "contentType": "${request.body.contentType}" },
      "connect": { "storage": "storage" }
    }
  ],
  "result": "${upload}"
}
```

```bash guide-test
blokctl check
blokctl test storage/presign-upload@1

blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

curl -s -X POST http://127.0.0.1:3000/me/avatar -H 'authorization: Bearer dev:ana' \
  -H 'content-type: application/json' -d '{"contentType": "image/png"}' \
  | grep '"uploadUrl":"https://files.example.com/uploads/avatars/ana?expires='

# Not signed in: 401. A type the route does not accept: 422.
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/me/avatar \
  -H 'content-type: application/json' -d '{"contentType": "image/png"}')" = 401
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/me/avatar \
  -H 'authorization: Bearer dev:ana' -H 'content-type: application/json' \
  -d '{"contentType": "text/html"}')" = 422
kill %1
```

## What the URL is

On `s3` and `r2` the block signs an AWS Signature V4 query-presigned `PUT`
(path-style `<endpoint>/<bucket>/<key>`) from the `storage` connection's
`accessKeyId`, `secretAccessKey`, `bucket` and `region` or `endpoint` (`accountId`
for R2), so the browser uploads straight to the bucket. `storage/delete-object@1`
and `POST /storage/delete` remove an object with a signed `DELETE`. The `local`
adapter only signs a URL for tests: no server accepts uploads on it.

The handler is ejected into your project, so either change is yours to make and
`blokctl upgrade` three-way merges later block versions with it. For signed
*download* links of your own, the built-in `url/sign@1` and `url/verify@1`
nodes do the same job without a block.

## Pitfalls

- **Never store uploads on the server's disk**, not even with the `local`
  adapter: replicas and redeploys lose them.
- **Derive the key on the server** (`avatars/${auth.subject}`), and accept only the
  content types you expect.
- **Keep the bucket keys in the connection**, never in a workflow or in
  `blok.json`; node tests use the fake one in `presign.test.json`.
- **The URL expires in 15 minutes**; ask for a new one when an upload is retried later.

## Reference

- [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [ADR 0042: third-party packages per language](../architecture/adr-0042-third-party-packages-per-language.md),
  [security model](../history/architecture/security-model.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [contract reference](../reference/contract.md), [versioning](../releases/versioning.md)
