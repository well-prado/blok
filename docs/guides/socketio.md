# Answer Socket.IO clients

A page or a worker of your own should use a [live route](live-routes.md) or a [realtime channel](realtime.md): both are
plain HTTP. When the client is somebody else's and speaks only Socket.IO, an app answers it from `blok.json`: a node lets
the client in, a node answers each event it sends, and what your app publishes to a channel reaches it as an event.

## Example: workers that follow their own team's jobs

```bash guide-test
blokctl init jobs --runtimes runtime.nodejs && cd jobs
```

```sql file=migrations/0001_jobs.sql
CREATE TABLE worker_keys (key_hash TEXT PRIMARY KEY NOT NULL, team TEXT NOT NULL);
CREATE TABLE teams_away (team TEXT PRIMARY KEY NOT NULL, since BIGINT NOT NULL);
CREATE TABLE jobs (id TEXT PRIMARY KEY NOT NULL, team TEXT NOT NULL, status TEXT NOT NULL);
-- The keys are key-red and key-blue.
INSERT INTO worker_keys VALUES
    ('d8d1bf19f8288fb64a555169a9a469d4248b246c411d673bbc3b6901087b581d', 'red'),
    ('b5e41194449b3495c705c936e2c5d29536d52e8aaf9247f5066d07c9f48da49f', 'blue');
INSERT INTO jobs VALUES ('j1', 'red', 'running'), ('j2', 'blue', 'running');
```

The `connect` node gets `{ namespace, headers, auth }`: the request headers you listed (`authorization` when you list none)
and what the client gave in its `auth` option. It returns what to remember of the client in `session`. To refuse, it fails
with an error it declares; the client gets its message in `connect_error`.

```json file=nodes/v1/connect/connect.contract.json
{
  "id": "workers/connect@1",
  "description": "Lets a worker with a known key into the /workers namespace.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["namespace", "headers"],
    "properties": {
      "namespace": { "type": "string" },
      "headers": { "type": "object" },
      "auth": {}
    }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["session"],
    "properties": {
      "session": {
        "type": "object",
        "additionalProperties": false,
        "required": ["team"],
        "properties": { "team": { "type": "string" } }
      }
    }
  },
  "errors": ["unauthorized"],
  "effects": ["db.read"],
  "reuse": { "checked": ["db/query@1"], "why": "The host reads session, not rows, and the key is hashed first." }
}
```

```js file=nodes/v1/connect/connect.mjs
import { createHash } from "node:crypto";

export default async function execute({ headers }, ctx) {
  const key = (headers.authorization ?? "").replace(/^Bearer /, "");
  const hash = createHash("sha256").update(key).digest("hex");
  const { rows } = await ctx.sql("SELECT team FROM worker_keys WHERE key_hash = $1", [hash]);
  if (!rows.length) throw Object.assign(new Error("Unknown worker key."), { code: "unauthorized" });
  return { session: { team: rows[0].team } };
}
```

An event node gets `{ namespace, event, args, session }` and says which channels to `join` and to `leave`. It is the only
check there is: join a client only to what its `session` may follow.

```json file=nodes/v1/follow/follow.contract.json
{
  "id": "jobs/follow@1",
  "description": "Follows, or stops following, the jobs of the worker's own team.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["namespace", "event", "args", "session"],
    "properties": {
      "namespace": { "type": "string" },
      "event": { "enum": ["job:follow", "job:unfollow"] },
      "args": { "type": "array", "minItems": 1, "items": { "type": "string" } },
      "session": { "type": "object" }
    }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "properties": {
      "join": { "type": "array", "items": { "type": "string" } },
      "leave": { "type": "array", "items": { "type": "string" } },
      "ack": { "type": "object" }
    }
  },
  "errors": ["job_not_found"],
  "effects": ["db.read"],
  "reuse": { "checked": ["db/query@1"], "why": "The host reads join, leave and ack, not rows." }
}
```

```js file=nodes/v1/follow/follow.mjs
export default async function execute({ event, args: [id], session }, ctx) {
  const channel = `job:${id}`;
  if (event === "job:unfollow") return { leave: [channel] };
  const { rows } = await ctx.sql("SELECT status FROM jobs WHERE id = $1 AND team = $2", [id, session.team]);
  if (!rows.length) throw Object.assign(new Error("No such job."), { code: "job_not_found" });
  return { join: [channel], ack: { status: rows[0].status } };
}
```

A `disconnect` node hears that a client left: `{ namespace, session, others }`, where `others` is how many connections with the
same `session` are still open (another tab, another worker of the team). Nothing reads its answer. It may be told twice, so
it writes only what may be repeated and declares `db.touch`:

```json file=nodes/v1/left/left.contract.json
{
  "id": "workers/left@1",
  "description": "Notes when the last worker of a team left.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["namespace", "session", "others"],
    "properties": {
      "namespace": { "type": "string" },
      "session": { "type": "object" },
      "others": { "type": "integer" }
    }
  },
  "output": { "type": "object", "additionalProperties": false, "properties": {} },
  "effects": ["db.touch"],
  "reuse": { "checked": ["db/touch@1"], "why": "The host calls it with others, which decides whether to write." }
}
```

```js file=nodes/v1/left/left.mjs
export default async function execute({ session, others }, ctx) {
  if (others === 0) {
    await ctx.sql(
      "INSERT INTO teams_away (team, since) VALUES ($1, $2) ON CONFLICT (team) DO UPDATE SET since = excluded.since",
      [session.team, ctx.now],
    );
  }
  return {};
}
```

Each node has its test, as any other:

```json file=nodes/v1/left/left.test.json
{
  "node": "workers/left@1",
  "now": "2026-01-01T00:00:00Z",
  "cases": [
    {
      "name": "the last one",
      "input": { "namespace": "/workers", "session": { "team": "red" }, "others": 0 },
      "expect": { "output": {}, "sql": [{ "sql": "SELECT team FROM teams_away", "rows": [{ "team": "red" }] }] }
    },
    {
      "name": "another is still there",
      "input": { "namespace": "/workers", "session": { "team": "blue" }, "others": 1 },
      "expect": { "output": {}, "sql": [{ "sql": "SELECT team FROM teams_away WHERE team = 'blue'", "rows": [] }] }
    }
  ]
}
```

```json file=nodes/v1/connect/connect.test.json
{
  "node": "workers/connect@1",
  "cases": [
    {
      "name": "a known key",
      "input": { "namespace": "/workers", "headers": { "authorization": "Bearer key-red" }, "auth": null },
      "expect": { "output": { "session": { "team": "red" } } }
    },
    {
      "name": "no key",
      "input": { "namespace": "/workers", "headers": {}, "auth": null },
      "expect": { "error": "unauthorized" }
    }
  ]
}
```

```json file=nodes/v1/follow/follow.test.json
{
  "node": "jobs/follow@1",
  "cases": [
    {
      "name": "a job of the team",
      "input": { "namespace": "/workers", "event": "job:follow", "args": ["j1"], "session": { "team": "red" } },
      "expect": { "output": { "join": ["job:j1"], "ack": { "status": "running" } } }
    },
    {
      "name": "a job of another team",
      "input": { "namespace": "/workers", "event": "job:follow", "args": ["j2"], "session": { "team": "red" } },
      "expect": { "error": "job_not_found" }
    },
    {
      "name": "stops following",
      "input": { "namespace": "/workers", "event": "job:unfollow", "args": ["j1"], "session": { "team": "red" } },
      "expect": { "output": { "leave": ["job:j1"] } }
    }
  ]
}
```

A message `{ "event": "<name>", "args": [..] }` published to a channel reaches the clients that joined it as that event. Any
other message reaches them as `message`. Here a route ends a job and tells whoever follows it, in one transaction:

```sql file=queries/finish-job.sql
UPDATE jobs SET status = 'done' WHERE id = :id
```

```json file=workflows/v1/jobs/finish/finish.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "jobs/finish",
  "version": "1",
  "description": "Ends a job and tells the workers that follow it.",
  "trigger": { "http": { "method": "POST", "path": "/jobs/:id/finish", "errors": { "sql_expect_failed": 404, "invalid_input": 400 } } },
  "steps": [
    {
      "transaction": "end",
      "steps": [
        { "name": "job", "node": "db/write@1", "inputs": { "query": "finish-job", "params": { "id": "${request.params.id}" }, "expect": 1 } },
        {
          "name": "tell",
          "node": "realtime/publish@1",
          "inputs": {
            "channel": "job:${request.params.id}",
            "payload": { "event": "job:changed", "args": [{ "id": "${request.params.id}", "status": "done" }] }
          }
        }
      ]
    }
  ],
  "result": { "ok": true }
}
```

Then the endpoint. `blokctl check` refuses a node that does not fit:

```bash guide-test
jq '.realtime = { "socketio": { "namespaces": { "/workers": {
  "connect": "workers/connect@1",
  "disconnect": "workers/left@1",
  "channels": ["job:"],
  "on": { "job:follow": "jobs/follow@1", "job:unfollow": "jobs/follow@1" }
} } } }' blok.json > next.json
mv next.json blok.json
blokctl check
blokctl test
```

The official client, unchanged:

```js file=worker.mjs
import { io } from "socket.io-client";

const connect = (key) =>
  io("http://127.0.0.1:3000/workers", { transports: ["websocket"], extraHeaders: { Authorization: `Bearer ${key}` } });

const stranger = connect("nope");
const refused = await new Promise((done) => stranger.on("connect_error", done));
console.log(refused.message, refused.data.code);

const worker = connect("key-red");
await new Promise((done) => worker.on("connect", done));
console.log(await worker.emitWithAck("job:follow", "j2"));
console.log(await worker.emitWithAck("job:follow", "j1"));
const changed = new Promise((done) => worker.on("job:changed", done));
await fetch("http://127.0.0.1:3000/jobs/j1/finish", { method: "POST" });
console.log(await changed);
process.exit(0);
```

```bash guide-test requires=bun
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
mkdir client && cp worker.mjs client/ && cd client
echo '{ "type": "module" }' > package.json
bun add socket.io-client@4.8.4
timeout 20 bun worker.mjs | tee out.txt
cat > want.txt <<'END'
Unknown worker key. unauthorized
{ error: { code: "job_not_found", message: "No such job." } }
{ status: "running" }
{ id: "j1", status: "done" }
END
diff <(tr -d ' \n' < out.txt | tr -d ',') <(tr -d ' \n' < want.txt | tr -d ',')
kill %1
```

## Reference

| `realtime.socketio` | |
|---|---|
| `path` | Where the client connects, its `path` option (`/socket.io/`). |
| `namespaces.<name>.connect` | The node that lets a client in: `{ namespace, headers, auth }` to `{ session?, join?, expiresAt? }`. At `expiresAt` (unix ms) the client is disconnected. |
| `namespaces.<name>.connect` as `{ "node", "connect" }` | The same node with its connections bound, for one that checks a signed token: `"connect": { "key": "signing" }`. |
| `namespaces.<name>.query` | The parameters of the client's `query` option that node gets, as `query`: `["token"]` for `io(url, { query: { token } })`. One the client leaves out is absent. An address may be kept in a proxy's log, so prefer `auth` in a client of your own. |
| `namespaces.<name>.headers` | The request headers that node gets, `["authorization"]` when absent. |
| `namespaces.<name>.ip` | `true`: that node also gets `ip`, the caller's address, for a key that works from some addresses only. When the host cannot tell it, the connection is closed and the node is not asked. |
| `namespaces.<name>.channels` | How the channels its clients may join begin. |
| `namespaces.<name>.maxChannels` | How many channels one connection may join there (1,000). |
| `namespaces.<name>.on` | A node per event: `{ namespace, event, args, session }` to `{ join?, leave?, ack? }`. `ack` answers a client that waits (`emitWithAck`). |
| `namespaces.<name>.disconnect` | The node told that a client left: `{ namespace, session, others }`. It takes `{ "node", "connect" }` too. |

Publish with `realtime/publish@1`, `ctx.kv.publish(channel, payload)` or, on Postgres, `pg_notify` in plain SQL
([live routes](live-routes.md#tell-the-channel)). On Postgres every replica's clients hear it.

## Pitfalls

- **WebSocket only.** A client must connect with `transports: ["websocket"]`; long polling is answered with 400, since it would need
  each client to reach the same replica every time. Binary data closes the connection.
- **The nodes only read** (`db.read`, `db.touch`, `kv.read`, `http.read`, `network.read`), and only `connect` and `disconnect` may bind connections. A client
  that wants to change something calls a route.
- **`disconnect` runs however the client left:** it said so, its time was up, its line dropped (heard within 45 s) or its server died
  (another replica tells the node within 40 s, or the app when it starts again). When the node fails for a passing reason it is
  told again, up to 5 times. It may also `ctx.kv.publish` (`kv`), to say who left. The host keeps the `session` of an open connection
  in `blok_sockets` until then, so keep secrets out of it, as `connect` should anyway.
- **What is said is not stored.** A client that was away missed what was said, so it must read the state again when it connects, as Socket.IO's
  own documentation says. Subscribe again on each `connect`: a connection starts with no channels but those of `join`.
- **A refused client does not try again by itself; one whose node could not answer does.** When the database is down, the host closes the
  connection instead of refusing.
- **An event whose node fails** answers a waiting client with `{ "error": { "code", "message" } }`, and is logged when the failure is not one the
  node declares.
- **The channels are the app's own.** `/__blok/realtime` closes the ones `channels` names, unless `realtime.authorize` opens them. A
  connection joins at most `maxChannels` of them (the rest are logged and not joined), and a message it sends holds at most 64 KiB.
- **A page of another site is refused** when it comes with the browser's cookies.
- **An open connection keeps the app awake**, as any WebSocket does.
