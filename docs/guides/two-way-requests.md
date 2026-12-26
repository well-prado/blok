# Requests that talk both ways

Some clients keep one request open, send messages in it, and wait for the answer to each one before they close it. gRPC, Connect
and S2's `s2s` protocol work like this. This guide answers such a client with `frames` on an http trigger.

You need a client that speaks HTTP/2 (`node:http2` here; `curl` cannot do it).

## Example: a chat that confirms each message

A message is its length in 3 bytes, then the text. The trigger's `frames` names the workflow that takes each one. The answer goes
back at once, framed the same way.

```bash guide-test
blokctl init chat --runtimes runtime.nodejs
cd chat
mkdir -p migrations queries/chats workflows/v1/chats/take workflows/v1/chats/send
```

```sql file=migrations/0001_messages.sql
CREATE TABLE messages (chat_id TEXT NOT NULL, id TEXT NOT NULL, said TEXT NOT NULL,
    PRIMARY KEY (chat_id, id));
```

```sql file=queries/chats/add.sql
INSERT INTO messages (chat_id, id, said) VALUES (:chat, :id, :said) ON CONFLICT (chat_id, id) DO NOTHING
```

`workflows/chats/take@1` gets one message as `${request.body.frame}`, in base64 and without its length, with the request's params,
headers and `${auth}`. It answers `{ "frame" }`, in base64 too. Here a message is `{ "id", "said" }`:

```json file=workflows/v1/chats/take/take.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "chats/take",
  "description": "Keeps one message of a chat and confirms it.",
  "version": "1.0.0",
  "steps": [
    { "name": "text", "node": "encode/base64@1", "inputs": { "mode": "decode", "value": "${request.body.frame}" } },
    {
      "name": "message",
      "node": "json/parse@1",
      "inputs": { "text": "${text.value}" },
      "output": {
        "type": "object",
        "additionalProperties": false,
        "required": ["value"],
        "properties": {
          "value": {
            "type": "object",
            "required": ["id", "said"],
            "properties": { "id": { "type": "string" }, "said": { "type": "string" } }
          }
        }
      }
    },
    {
      "name": "kept",
      "node": "db/write@1",
      "inputs": {
        "query": "chats/add",
        "params": { "chat": "${request.params.id}", "id": "${message.value.id}", "said": "${message.value.said}" }
      }
    },
    { "name": "ack", "node": "encode/base64@1", "inputs": { "value": "kept ${message.value.id}" } }
  ],
  "result": { "frame": "${ack.value}" }
}
```

A request of another content type is an ordinary one, and runs the route's own workflow:

```json file=workflows/v1/chats/send/send.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "chats/send",
  "description": "Takes the messages of a chat, one in JSON or many in one open request.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/chats/:id/messages",
      "errors": { "invalid_base64": 400, "not_text": 400, "invalid_json": 400 },
      "body": {
        "type": "object",
        "required": ["id", "said"],
        "properties": { "id": { "type": "string" }, "said": { "type": "string" } }
      },
      "frames": {
        "run": "workflows/chats/take@1",
        "prefix": { "bytes": 3 },
        "contentTypes": ["application/x-chat"],
        "idle": "15m"
      }
    }
  },
  "steps": [
    {
      "name": "kept",
      "node": "db/write@1",
      "inputs": {
        "query": "chats/add",
        "params": { "chat": "${request.params.id}", "id": "${request.body.id}", "said": "${request.body.said}" }
      }
    }
  ],
  "result": { "id": "${request.body.id}" }
}
```

Its test sends messages with `"frames"` in place of `"body"`, each in base64 without its length, and reads the answers the same way:

```json file=workflows/v1/chats/send/send.test.json
{
  "cases": [
    {
      "name": "each message is confirmed",
      "request": { "path": "/chats/c1/messages", "frames": ["eyJpZCI6IjEiLCJzYWlkIjoiaGkifQ==", "eyJpZCI6IjIiLCJzYWlkIjoieW8ifQ=="] },
      "expect": {
        "status": 200,
        "body": ["a2VwdCAx", "a2VwdCAy"],
        "sql": [{ "sql": "SELECT said FROM messages ORDER BY id", "rows": [{ "said": "hi" }, { "said": "yo" }] }]
      }
    },
    {
      "name": "a first message that is not JSON is an ordinary error",
      "request": { "path": "/chats/c1/messages", "frames": ["b29wcw=="] },
      "expect": { "status": 400, "body": { "error": "invalid_json" } }
    },
    {
      "name": "one message in JSON",
      "request": { "path": "/chats/c1/messages", "body": { "id": "1", "said": "hi" } },
      "expect": { "status": 200, "body": { "id": "1" } }
    }
  ]
}
```

The client sends the next message only after it heard about the one before:

```js file=client.mjs
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { connect } from "node:http2";

const [url, count, ca] = [process.argv[2], Number(process.argv[3]), process.argv[4]];
const session = connect(url, ca ? { ca: readFileSync(ca), servername: "chat.example.com" } : {});
const stream = session.request({
  ":method": "POST",
  ":path": "/chats/c2/messages",
  ":authority": "chat.example.com",
  "content-type": "application/x-chat",
});

function frame(text) {
  const message = Buffer.from(text);
  const length = Buffer.alloc(3);
  length.writeUIntBE(message.length, 0, 3);
  return Buffer.concat([length, message]);
}

let held = Buffer.alloc(0);
async function answer() {
  while (held.length < 3 || held.length < 3 + held.readUIntBE(0, 3)) {
    const [chunk] = await once(stream, "data");
    held = Buffer.concat([held, chunk]);
  }
  const end = 3 + held.readUIntBE(0, 3);
  const text = held.subarray(3, end).toString();
  held = held.subarray(end);
  return text;
}

for (let id = 1; id <= count; id++) {
  stream.write(frame(JSON.stringify({ id: String(id), said: "hi" })));
  const got = await answer();
  if (got !== `kept ${id}`) throw new Error(`message ${id} was answered "${got}"`);
}
const ended = once(stream, "end");
stream.end();
await ended;
session.close();
console.log(`${count} messages confirmed, one by one`);
```

```bash guide-test
blokctl check
blokctl test workflows/v1/chats/send
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
node client.mjs http://127.0.0.1:3000 200 | grep '200 messages confirmed'
```

## Behind the edge

[`blokctl edge`](edge.md) passes the messages on as they come, both ways, in HTTP/2 over TLS:

```bash guide-test
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 \
  -subj "/CN=chat.example.com" -addext "subjectAltName=DNS:chat.example.com" \
  -addext "basicConstraints=critical,CA:FALSE" -keyout chat.key -out chat.pem
chmod 600 chat.key
```

```json file=edge.json
{
  "listen": { "https": "127.0.0.1:18453", "http": "127.0.0.1:18090", "admin": "127.0.0.1:19190" },
  "routes": [{ "hosts": ["chat.example.com"], "upstreams": ["127.0.0.1:3000"] }],
  "certs": [{ "cert": "chat.pem", "key": "chat.key" }]
}
```

```bash guide-test
blokctl edge --config edge.json &
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:19190/health
node client.mjs https://127.0.0.1:18453 200 chat.pem | grep '200 messages confirmed'
```

## What to know

- **Take a message twice without harm.** A connection can break after a message was kept and before its answer arrived, and the client
  sends it again. An id of the client's and `ON CONFLICT DO NOTHING` is enough.
- **Messages run one after the other.** The next one is read after the run before it ended, so a client that sends faster is slowed down.
- **The response starts with the first answer.** If the first message fails, the client gets that error as an ordinary response, with the
  status the route's `errors` gives it. After that the 200 is out, so a failure cuts the connection: a clean end would say that every
  message was taken. A protocol with an error message of its own answers it as a `frame` with `"end": true`.
- **The answer may be `{}`**, and then the client hears nothing about that message. `"end": true` closes the response after this one.
- **`prefix.skip`** is for a length that comes after other bytes of the message. gRPC and Connect have 1 byte of flags and then 4 of
  length: `{ "skip": 1, "bytes": 4 }`. The flags are the first byte of `${request.body.frame}` and of your answer's `frame`.
- **Bytes that are not text** (protobuf) go to a node that decodes the base64.
- `auth`, `rateLimit` and `query` are checked before the first message. When the caller's token expires or is revoked, the connection is cut at the next one.
- `signature`, `idempotency`, `lines` and `live` do not go with `frames`, and `blokctl check` says so. A `body` schema is for the
  ordinary requests of the route.
- **Something in between that speaks HTTP/1.1 may break it.** Many proxies hold a request back until its body ended. `blokctl serve`, `dev`
  and `edge` do not. The edge waits at most a minute for the first answer.
- A server that stops cuts the open requests between two messages, and the client goes on with another replica.

| Answer | When |
|---|---|
| 408 `request_timeout` | No bytes came for `idle` (1 minute), before the first answer. |
| 413 `payload_too_large` | A first message over `maxFrameBytes` (1 MiB). |
| 400 `invalid_request` | The body ended inside the first message. |
| 503 `frame_not_taken` | The first message failed with an error that passes by itself, or the server is stopping. Send it again. |
| the workflow's error | With the status the route's `errors` gives it. |

## Reference

- [Workflow reference](../reference/workflow.md), `trigger.http.frames`
- [Long and binary bodies](streaming.md), for a body in one direction
- [ADR 0067: requests that talk both ways](../architecture/adr-0067-requests-that-talk-both-ways.md)
