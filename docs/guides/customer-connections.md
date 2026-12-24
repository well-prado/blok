# A connection for each customer

`connect` binds a node to a connection of the project: one Slack token, one Stripe key, yours. When each customer connects an
account of their own, the token is a row. This guide keeps those tokens encrypted and gives each call the right one with `sealed`.

## Example: each team's own chat account

```bash guide-test
blokctl init alerts --runtimes runtime.nodejs
cd alerts
blokctl connection add secret --name token-key --field secret=$(openssl rand -hex 32)
mkdir -p migrations queries/teams workflows/v1/teams/connect workflows/v1/teams/alert
```

```sql file=migrations/0001_teams.sql
CREATE TABLE teams (id TEXT PRIMARY KEY, chat_token TEXT NOT NULL);
```

```sql file=queries/teams/connect.sql
INSERT INTO teams (id, chat_token) VALUES (:id, :token)
ON CONFLICT (id) DO UPDATE SET chat_token = excluded.chat_token
```

```sql file=queries/teams/token.sql
SELECT chat_token FROM teams WHERE id = :id
```

One route encrypts the token a team gives you, with the key in the connection `token-key`. `aad` ties the text to the team: copied to
another team's row, it does not open.

```json file=workflows/v1/teams/connect/connect.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "teams/connect",
  "description": "Keeps the chat token of a team, encrypted.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "PUT",
      "path": "/teams/:id/chat",
      "status": 204,
      "errors": { "key_missing": 500, "key_invalid": 500, "random_unavailable": 500, "sql_expect_failed": 500 },
      "body": {
        "type": "object",
        "required": ["token"],
        "properties": { "token": { "type": "string", "minLength": 1 } }
      }
    }
  },
  "steps": [
    {
      "name": "locked",
      "node": "crypto/encrypt@1",
      "connect": { "key": "token-key" },
      "inputs": { "plaintext": "Bearer ${request.body.token}", "aad": "${request.params.id}" }
    },
    {
      "name": "kept",
      "node": "db/write@1",
      "inputs": {
        "query": "teams/connect",
        "params": { "id": "${request.params.id}", "token": "${locked.ciphertext}" },
        "expect": 1
      }
    }
  ]
}
```

The other route reads the row and calls the service. `sealed` names the node's connection handle, as `connect` does, and says where its
fields come from. `http/request@1` sends each field of its `auth` connection as a header, so `field` is `authorization`:

```json file=workflows/v1/teams/alert/alert.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "teams/alert",
  "description": "Posts an alert to a team's own chat account.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/teams/:id/alerts",
      "errors": { "not_connected": 409, "http_refused": 502, "http_busy": 503, "http_unreachable": 503, "http_lost": 502 },
      "body": {
        "type": "object",
        "required": ["text"],
        "properties": { "text": { "type": "string" } }
      }
    }
  },
  "steps": [
    { "name": "team", "node": "db/query@1", "inputs": { "query": "teams/token", "params": { "id": "${request.params.id}" } } },
    { "fail": "not_connected", "if": "${team.rows.0} == null", "message": "This team has not connected its chat account." },
    {
      "name": "sent",
      "node": "http/request@1",
      "sealed": {
        "auth": {
          "value": "${team.rows.0.chat_token}",
          "key": "token-key",
          "field": "authorization",
          "aad": "${request.params.id}"
        }
      },
      "inputs": { "method": "POST", "url": "http://127.0.0.1:4010/messages", "body": { "text": "${request.body.text}" } }
    }
  ],
  "result": { "sentAs": "${sent.body.as}" }
}
```

A stand-in for the chat service answers who called it:

```js file=chat.mjs
import { createServer } from "node:http";

createServer((req, res) => {
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ as: `account of ${req.headers.authorization?.slice(-3)}` }));
}).listen(4010, "127.0.0.1");
```

```bash guide-test
blokctl check
node chat.mjs &
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

for team in ana bia; do
  curl -sf -X PUT "http://127.0.0.1:3000/teams/$team/chat" -H 'content-type: application/json' \
    -d "{\"token\": \"chat-token-of-$team\"}"
done
alert() { curl -s -X POST "http://127.0.0.1:3000/teams/$1/alerts" -H 'content-type: application/json' -d '{"text": "Disk full"}'; }
alert ana | grep '"account of ana"'
alert bia | grep '"account of bia"'
alert carla | grep '"not_connected"'
```

Neither the database nor a run holds a token:

```bash guide-test
if grep -aq "chat-token-of" .blok/dev.sqlite*; then echo "a token was stored"; exit 1; fi
```

## With a connector

A connector's node works the same way, with the field its README names. A Slack bot token for `slack/send-message@1`:

```json
"sealed": { "slack": { "value": "${team.rows.0.slack_token}", "key": "token-key", "field": "botToken", "aad": "${team.rows.0.id}" } }
```

- **More than one field:** encrypt a JSON object (`{"botToken": "..", "appToken": ".."}`) and leave `field` out.
- **Some fields are yours:** bind them with `connect` on the same handle. The opened fields are laid over them.

## What to know

- **The host opens the text right before the node is called.** The run, its journal and Studio keep the encrypted text. A retry opens it
  again.
- **Do not open it yourself.** A `crypto/decrypt@1` step returns the token as its output, which the journal keeps while the run is open,
  and an input of `http/request@1` is kept the same way.
- **A row that holds nothing** fails with `missing_connection`. Test for it first, as `not_connected` does above.
- **A text that does not open** (another row's, a changed one, a lost key) fails with `sealed_connection_invalid` and is not retried.
- **To rotate the key**, put the new one in `secret` with a new `kid`, and the old one in `previous` as `kid:key`.
- **A database** cannot be sealed: `connect` a `sql` connection.
- `budgets` count by the name in `connect`, so a handle that is only sealed has none.

## Reference

- [Workflow reference](../reference/workflow.md), `sealed` on a step
- [ADR 0068: a connection from a row](../architecture/adr-0068-a-connection-from-a-row.md)
- [Webhooks](webhooks.md), for the other direction
