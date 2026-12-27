# Calling an outside service

`http/request@1` calls any address: JSON, text, files, a form with files, with the key kept in a connection. Look for a ready
connector first (`blokctl catalog search <words>`); this node is for the services that have none.

## Where the key goes

The key is a connection of the project, bound to the node's handle `auth` with `connect`:

| The service wants | Field of the connection | In the step |
|---|---|---|
| a header | `authorization=Bearer ...`, or `x-api-key=...`: the field's name is the header's | nothing else |
| `Authorization: Bearer` with an [account BLOK keeps signed in](connected-accounts.md) | nothing by hand: `"connect": { "auth": "<the account>" }` | nothing else: only its token goes |
| the address (`?key=...`) | `key=...`: the field's name is the parameter's | `"queryAuth": ["key"]` |

Never put a key in `headers`, `query` or `url`: the run keeps its inputs. A key of the connection is not in the run, its journal,
the logs or the error messages, and an answer that repeats the address (the link to the next page) has `[REDACTED]` in its place.
That link still works in the next request: the key goes back where it was. A redirect to another host takes no key along.

## Files

A file is `{ "contentBase64", "contentType"?, "filename"? }`, as in `zip/create@1`, `xlsx/read@1` and the catalog's nodes.

| To | Give the step |
|---|---|
| download a file | `"answerAs": "file"`: `${step.body}` is the file, with its `size` |
| send a file as the whole body | `"file": "${step.body}"` |
| send a form with files | `"form": { "caption": "Hi", "image": "${step.body}" }` |

`file` and `form` also take a file a route received in a form (`${request.body.image}`) as it is. In a form, a list repeats its field,
and the files go after the text fields.

A step sends or takes up to 10 MB of files. `maxBytes` sets another limit for a download, up to 16 MB; past the limit the step fails
with `http_too_large`. A durable run keeps the files its steps return in the database: for larger or many files, use
[storage](storage.md) and pass the key.

## Example: copy a photo from one service to another

```bash guide-test
blokctl init photos --runtimes runtime.nodejs
cd photos
blokctl connection add http --name gallery --field key=gallery-secret-123
blokctl connection add http --name album --field x-api-key=album-secret-456
mkdir -p workflows/v1/photos/copy
```

The gallery takes its key in the address, the album in a header:

```json file=workflows/v1/photos/copy/copy.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "photos/copy",
  "description": "Copies a photo from the gallery to the album.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/photos/:id/copy",
      "errors": { "http_refused": 502, "http_busy": 503, "http_unreachable": 503, "http_lost": 502, "http_too_large": 502 }
    }
  },
  "steps": [
    {
      "name": "photo",
      "node": "http/request@1",
      "connect": { "auth": "gallery" },
      "inputs": {
        "url": "http://127.0.0.1:4011/photos/${request.params.id}.png",
        "queryAuth": ["key"],
        "answerAs": "file",
        "maxBytes": 1000000
      }
    },
    {
      "name": "copied",
      "node": "http/request@1",
      "connect": { "auth": "album" },
      "inputs": {
        "method": "POST",
        "url": "http://127.0.0.1:4011/album",
        "form": { "caption": "Photo ${request.params.id}", "image": "${photo.body}" }
      }
    }
  ],
  "result": { "size": "${photo.body.size}", "album": "${copied.body}" }
}
```

A stand-in for both services:

```js file=services.mjs
import { createServer } from "node:http";

const PNG = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff]);

createServer(async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  if (url.pathname.startsWith("/photos/")) {
    if (url.searchParams.get("key") !== "gallery-secret-123") return res.writeHead(403).end();
    if (url.pathname !== "/photos/7.png") return res.writeHead(404).end(`nothing at ${req.url}`);
    return res.writeHead(200, { "content-type": "image/png", link: `<${req.url}>; rel="canonical"` }).end(PNG);
  }
  if (req.headers["x-api-key"] !== "album-secret-456") return res.writeHead(403).end();
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const form = await new Response(Buffer.concat(chunks), { headers: { "content-type": req.headers["content-type"] } }).formData();
  const image = form.get("image");
  const same = PNG.equals(Buffer.from(await image.arrayBuffer()));
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ caption: form.get("caption"), name: image.name, type: image.type, same }));
}).listen(4011, "127.0.0.1");
```

```bash guide-test
blokctl check
node services.mjs &
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

curl -s -X POST http://127.0.0.1:3000/photos/7/copy | tee copied.json
grep '"size":10' copied.json
grep '"same":true' copied.json
grep '"name":"7.png"' copied.json
curl -s -X POST http://127.0.0.1:3000/photos/8/copy | tee missing.json
grep 'http_refused' missing.json
```

Both answers of the gallery repeat the address, with the key in it: the photo's in a `link` header, which the run keeps with the
step's output, and the missing one's in its text. Neither the database, where the runs are, nor the log holds a key:

```bash guide-test
if grep -aq "gallery-secret\|album-secret" .blok/dev.sqlite* dev.log missing.json; then echo "a key was kept"; exit 1; fi
```

## When it fails

| Error | What happened | Tried again |
|---|---|---|
| `http_refused` | The service answered 4xx and did nothing. | no |
| `http_busy` | It answered 429 (or 408 to a request that is safe to repeat). | after its `Retry-After` |
| `http_unreachable` | The request never left: a wrong address, a closed port, a file that is not base64. | when the network was the reason |
| `http_lost` | A timeout, a cut connection or a 5xx: the service may have acted. | only when safe to repeat |
| `http_too_large` | The answer, or the files to send, passed the limit. | no |

A POST or PATCH is sent once, unless the service takes an idempotency key: then `"idempotencyHeader": "Idempotency-Key"` sends the
step's own key, the same on every try. The bytes of a form are the same on every try too.

## Common mistakes

- **Reading a binary answer without `answerAs`.** The body comes as text, and the bytes that are not text are lost.
- **Setting `content-type` for a form.** The node sets it, with the boundary the body uses.
- **An address somebody else gave.** Add `"redirect": "error"` and `maxBytes`. `blokctl serve` never calls the server's own network.

## Reference

- [Connected accounts](connected-accounts.md), for a service that asks for a sign-in
- [A connection for each customer](customer-connections.md): `sealed` works with `queryAuth`, the `field` being the parameter's name
- [Long and binary bodies](streaming.md), for what your own routes receive
