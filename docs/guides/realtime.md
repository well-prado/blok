# Realtime: channels, presence and who may use them

Every BLOK app serves realtime channels under `/__blok/realtime`. A channel is a name; whoever is
connected to it gets what is published to it, over WebSocket or Server-Sent Events, and sees who
else is there. Nothing is declared: a channel exists while somebody is in it.

| Request | What it does |
|---|---|
| `GET /__blok/realtime/ws/<channel>` | Joins over WebSocket: receives events, sends `{"type":"publish","event":"..","payload":..}`, `{"type":"presence","meta":{..}}` and `{"type":"ping"}`. |
| `GET /__blok/realtime/sse/<channel>` | Joins over Server-Sent Events, to receive only. |
| `POST /__blok/realtime/publish/<channel>` | Publishes `{"event": "..", "payload": ..}`. The event's name has 1 to 128 bytes and no line breaks or control characters (else 400 `invalid_event`, here and on the WebSocket). |
| `GET /__blok/realtime/presence/<channel>` | Who is in the channel. |
| `GET /__blok/realtime/channels` | The open channels the caller may read. |

A browser cannot set headers on a WebSocket: it signs in with the app's session cookie or with
`?token=<access token>`. `blokctl serve` asks every caller for a valid token; `blokctl dev` also lets
anonymous ones in. A node publishes with `ctx.kv.publish(channel, payload)`, up to 256 KiB of JSON. With more than one
replica, `"realtime": { "backplane": "postgres" }` in `blok.json` carries events between them. It needs a direct connection to
Postgres: behind a pooler, see `BLOK_DB_LISTEN_URL` in [deploy.md](deploy.md).

## Who may use a channel

- `user:<subject>` and `tenant:<id>` (and anything after another `:`) belong to that user and to that
  tenant's members alone.
- A channel under a prefix in `blok.json` `realtime.authorize` is decided by a node of your app.
- Any other channel is open to every caller. Do not publish anything private to it.

The node is called with `{ channel, caller }`. `caller` is `{ subject, tenantId?, roles, scopes }`, or
`null` when nobody is signed in. It returns `{ read, write }`: `read` joins the channel, sees its
presence and finds it in the list; `write` publishes to it. An error it declares means neither. The
longest prefix that fits the name decides, and `""` fits every name.

## Example: a page's channel is for those who can see the page

```bash guide-test
blokctl init wiki --runtimes runtime.nodejs
cd wiki
mkdir -p migrations nodes/v1/channel
```

```sql file=migrations/0001_pages.sql
CREATE TABLE page_members (page_id TEXT NOT NULL, user_id TEXT NOT NULL, role TEXT NOT NULL,
    PRIMARY KEY (page_id, user_id));
INSERT INTO page_members VALUES ('p1', 'ana', 'editor'), ('p1', 'gus', 'viewer');
```

The node looks the caller up. It only reads: its effects can be `db.read`, `db.touch`, `kv.read`,
`http.read` or `network.read`, and it binds no connection.

```json file=nodes/v1/channel/channel.contract.json
{
  "id": "pages/channel@1",
  "description": "Who may read and write the realtime channel of a page (page:<id>).",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["channel", "caller"],
    "properties": {
      "channel": { "type": "string" },
      "caller": { "type": ["object", "null"] }
    }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["read", "write"],
    "properties": { "read": { "type": "boolean" }, "write": { "type": "boolean" } }
  },
  "errors": [],
  "effects": ["db.read"],
  "reuse": { "checked": ["db/query@1"], "why": "A channel rule returns read and write, not rows." }
}
```

```js file=nodes/v1/channel/channel.mjs
export default async function execute({ channel, caller }, ctx) {
  if (!caller) return { read: false, write: false };
  const pageId = channel.slice("page:".length);
  const { rows } = await ctx.sql(
    "SELECT role FROM page_members WHERE page_id = $1 AND user_id = $2",
    [pageId, caller.subject],
  );
  return { read: rows.length > 0, write: rows[0]?.role === "editor" };
}
```

```json file=nodes/v1/channel/channel.test.json
{
  "node": "pages/channel@1",
  "cases": [
    {
      "name": "an editor reads and writes",
      "input": { "channel": "page:p1", "caller": { "subject": "ana", "roles": [], "scopes": [] } },
      "expect": { "output": { "read": true, "write": true } }
    },
    {
      "name": "a viewer only reads",
      "input": { "channel": "page:p1", "caller": { "subject": "gus", "roles": [], "scopes": [] } },
      "expect": { "output": { "read": true, "write": false } }
    },
    {
      "name": "nobody signed in gets nothing",
      "input": { "channel": "page:p1", "caller": null },
      "expect": { "output": { "read": false, "write": false } }
    }
  ]
}
```

Put it in charge of `page:` channels. `blokctl check` refuses a node that cannot decide:

```bash guide-test
jq '.realtime = { "authorize": { "page:": "pages/channel@1" } }' blok.json > next.json
mv next.json blok.json
blokctl check
blokctl test pages/channel@1
```

Now ana publishes, gus only reads, and eve gets nothing:

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

status() { curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer dev:$1" "${@:2}"; }
url=http://127.0.0.1:3000/__blok/realtime
json='content-type: application/json'
test "$(status ana -H "$json" -d '{"payload":"hi"}' $url/publish/page:p1)" = 202
test "$(status gus $url/presence/page:p1)" = 200
test "$(status gus -H "$json" -d '{"payload":"hi"}' $url/publish/page:p1)" = 403
test "$(status eve $url/presence/page:p1)" = 403
kill %1
```

## Publish from a workflow

`realtime/publish@1` (`{ "channel": "page:${page.id}", "payload": { "changed": true } }`) sends to the channel's subscribers on
every replica. In a `transaction` block the message leaves at the commit, and never when it rolls back. To stream rows as they
change, with their history and the route's own access rules, use a [live route](live-routes.md). A client that speaks only
Socket.IO connects to an [endpoint of its own](socketio.md).

## Pitfalls

- **The rule runs when a caller joins, not on every event.** Someone who loses access keeps the
  connection they have open until it closes, unless their token is
  [revoked](auth.md#revoke-a-token-before-it-expires), which closes it. So do not send through the channel what they must stop
  seeing at once: send "something changed" and let the page read it through a route that checks.
- **A rule that fails lets nobody in.** A database that does not answer gives 503
  `authorization_unavailable`; a refusal gives 403 `forbidden_channel`. On an open WebSocket, publishing
  without `write` answers `{"event":"error","error":"forbidden_channel"}` to the sender alone.
- **A reader is still seen.** Joining and `presence` updates reach everyone in the channel, so do not
  trust `meta` as if an editor had written it.
- **`GET /channels` calls the node once per open channel** with a rule. Keep the node to one indexed read.
- **A token with the `blok:studio` scope reaches every channel**, for Studio.
- **A channel a [live route](live-routes.md) listens to is closed here** until a rule opens it.
- **A rule never opens a `user:` or `tenant:` channel to others**; it can only narrow it.
