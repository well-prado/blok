# Connected accounts

Gmail, Google Sheets, Outlook, HubSpot, Salesforce and many others give an app a token that ends within an hour. Declare the
account in blok.json, sign in once, and BLOK gets the token, renews it before it ends and gives it to your nodes as
`ctx.connections.<name>.accessToken`. No route, table or cron of yours is involved, and no node sees the refresh token.

This guide is for accounts of the app itself: your company's mailbox, your spreadsheet. When each customer connects an account of
their own, see [A connection for each customer](customer-connections.md).

## Connect Gmail

1. In the Google Cloud console, make an OAuth client of type *Web application* and register the two addresses people come back to:
   `http://localhost:3000/.well-known/blok/oauth/callback` for your machine and
   `https://<your app>/.well-known/blok/oauth/callback` for the published app.
2. Keep the client's id and secret in a connection:

   ```bash
   blokctl connection add google --name google-app --field clientId=... --field clientSecret=...
   ```

3. Add the connector, use one of its nodes in a workflow, and connect the account:

   ```bash
   blokctl add connector gmail
   blokctl connection connect gmail --connector gmail
   ```

   `--connector` reads from the catalog where Google signs people in, writes the account in blok.json with the scopes of the nodes your
   workflows use, and opens the browser. Name more than one (`--connector gmail --connector google-sheets`) for one account that does both.
   `--no-sign-in` only writes the account, for somebody to sign in later, here or in [Studio](studio-api.md#bringing-something-new-into-the-project).

`blokctl dev` may be running or not: when it is, it answers the browser; when it is not, the command does. `--port` says which port to
use when yours is not 3000.

`blokctl connection status` then says:

```text
gmail                    ok             account  ana@example.com  token ends 2026-12-26 18:20 UTC
```

## What blok.json holds

The connector fills this in. For a service the catalog does not have, write it by hand from the service's OAuth page:

```json
{
  "connections": {
    "accounts": {
      "gmail": {
        "client": "google-app",
        "authorizeUrl": "https://accounts.google.com/o/oauth2/v2/auth",
        "tokenUrl": "https://oauth2.googleapis.com/token",
        "scopes": ["https://www.googleapis.com/auth/gmail.send"],
        "authorizeParams": { "access_type": "offline", "prompt": "consent" }
      }
    }
  }
}
```

- `client` names the connection with the OAuth client. Nothing in the account itself is secret, so it goes in Git.
- `fields` names the connection's fields when a node asks for others than `accessToken`: `{ "token": "access_token" }`, or
  `{ "accessToken": "access_token", "realmId": "callback.realmId" }` for a value the service sends back with the person.
- `{field}` or `{field:default}` in an address reads the client connection: Microsoft's is
  `https://login.microsoftonline.com/{tenant:common}/oauth2/v2.0/token`.
- `"callbackHost": "127.0.0.1"` is for a service that refuses `localhost` in the address a person comes back to
  (Spotify): on your machine the address is then `http://127.0.0.1:3000/.well-known/blok/oauth/callback`, which is
  the one to register. The published app's address stays the same.
- What the service does not tell (Harvest's `userAgent`, the name of your app) stays in an ordinary connection with the account's name:
  `blokctl connection add harvest --name harvest --field userAgent=...`. A node gets both together.

The other keys are in the [blok.json reference](../reference/blok-json.md).

## A service with no refresh token

Meta gives a token of about an hour, trades it for one of 60 days, and keeps each Facebook Page's token in a list. Three more keys say so:

```json
{
  "connections": {
    "accounts": {
      "page": {
        "client": "meta-app",
        "authorizeUrl": "https://www.facebook.com/v27.0/dialog/oauth",
        "tokenUrl": "https://graph.facebook.com/v27.0/oauth/access_token",
        "scopes": ["pages_show_list", "pages_manage_posts"],
        "scopeSeparator": ",",
        "pkce": false,
        "exchange": {
          "url": "https://graph.facebook.com/v27.0/oauth/access_token",
          "params": {
            "grant_type": "fb_exchange_token",
            "client_id": "{clientId}",
            "client_secret": "{clientSecret}",
            "fb_exchange_token": "{accessToken}"
          }
        },
        "choose": { "url": "https://graph.facebook.com/v27.0/me/accounts?limit=100", "items": "data", "label": "name" },
        "fields": { "accessToken": "chosen.access_token", "pageId": "chosen.id" }
      }
    }
  }
}
```

- `exchange` is asked once, right after the sign-in. The first token is not kept.
- `choose` asks for a list with the token. When it has more than one item, BLOK shows the person a page with a button for each, and nothing
  is connected until they pick. `fields` reads what they picked as `chosen.<path>`; an item without one of those fields is left out. It works
  for any service that lists what a person may use, such as organizations. BLOK reads one page of the list, so ask for enough items.
  `"only": { "product": "harvest" }` shows only the items with that value.
- `renew` has the same shape as `exchange` and renews a token with itself, as Instagram does. BLOK asks at half the token's life. A token
  that ended cannot be renewed: an account nobody uses for that long, in an app without `serve --workers`, has to be connected again.
- `values` gives fields that are the same for every token and are not secret, such as `{ "apiBase": "https://graph.instagram.com/v27.0" }`.

## An account with no person: an example you can run

Many services let the app itself ask for a token, with `"grant": "client_credentials"`. Google's service accounts use
`"grant": "jwt_bearer"`: the client connection holds `serviceAccount`, the text of the JSON key file, and `subject` when it acts for a
user of your Workspace. Neither needs a sign-in: the account connects itself the first time a step uses it.

```bash guide-test
blokctl init reports --runtimes runtime.nodejs
cd reports
blokctl connection add reports --name reports-app --field clientId=demo --field clientSecret=demo-secret
mkdir -p nodes/v1/reports/count workflows/v1/reports/count
```

A stand-in for the service, whose tokens last four seconds:

```js file=service.mjs
import { createServer } from 'node:http';
const issued = new Map();
createServer((req, res) => {
  const send = (status, body) => res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
  if (req.url === '/token') {
    const token = `token-${issued.size + 1}`;
    issued.set(token, Date.now() + 4000);
    return send(200, { access_token: token, expires_in: 4 });
  }
  if (req.url === '/issued') return send(200, issued.size);
  const token = (req.headers.authorization ?? '').replace('Bearer ', '');
  return (issued.get(token) ?? 0) > Date.now() ? send(200, { count: 7 }) : send(401, {});
}).listen(4817, '127.0.0.1');
```

The account, beside what `init` wrote in blok.json:

```bash guide-test
node -e '
const fs = require("fs");
const app = JSON.parse(fs.readFileSync("blok.json", "utf8"));
app.connections = { accounts: { reports: {
  client: "reports-app",
  grant: "client_credentials",
  tokenUrl: "http://127.0.0.1:4817/token",
} } };
fs.writeFileSync("blok.json", JSON.stringify(app, null, 2));
'
```

The node reads the token like any other field. When the service refuses it, the node says `unauthorized`:

```json file=nodes/v1/reports/count/count.contract.json
{
  "id": "reports/count@1",
  "description": "How many reports there are.",
  "input": { "type": "object", "additionalProperties": false, "properties": {} },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["count"],
    "properties": { "count": { "type": "integer" } }
  },
  "errors": ["unauthorized", "upstream_unavailable"],
  "retryable": ["upstream_unavailable"],
  "effects": ["http.read"],
  "connections": { "reports": { "provider": "reports" } }
}
```

```js file=nodes/v1/reports/count/count.mjs
export default async function execute(_input, ctx) {
  const { accessToken } = ctx.connections.reports;
  const res = await fetch('http://127.0.0.1:4817/reports', { headers: { authorization: `Bearer ${accessToken}` } });
  const fail = (code) => Object.assign(new Error(`The reports service answered ${res.status}.`), { code });
  if (res.status === 401) throw fail('unauthorized');
  if (!res.ok) throw fail('upstream_unavailable');
  return await res.json();
}
```

```json file=workflows/v1/reports/count/count.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "reports/count",
  "description": "Tells how many reports there are.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/reports/count", "errors": { "unauthorized": 502, "upstream_unavailable": 503 } } },
  "steps": [{ "name": "found", "node": "reports/count@1", "connect": { "reports": "reports" }, "inputs": {} }],
  "result": "${found}"
}
```

Ask for ten seconds. Every answer is good, though each token lasted four:

```bash guide-test
node service.mjs & service=$!
trap 'kill $service' EXIT
sleep 1
blokctl check
blokctl dev --port 3000 & dev=$!
trap 'kill $service $dev' EXIT
until curl -sf localhost:3000/health > /dev/null; do sleep 0.3; done
for _ in $(seq 20); do
  curl -sf localhost:3000/reports/count | grep '"count":7'
  sleep 0.5
done
test "$(curl -s 127.0.0.1:4817/issued)" -ge 3
blokctl connection status | tee status.txt
grep -E 'reports +ok' status.txt
```

## In production

- The app needs its database and `BLOK_SECRETS_KEY` (`openssl rand -base64 32`), the same on every replica. Tokens are sealed with
  it. Keep a copy apart from the database's backups: without it, each account has to be connected again
  ([what to do then](../architecture/connection-stores.md#when-the-key-is-lost)).
- Connect the published app from Studio, or from your terminal with its address, database, key and OAuth client:

  ```bash
  BLOK_SECRETS_KEY=... blokctl connection connect gmail --url https://app.example.com --db "$DATABASE_URL"
  ```

- Replicas share the account. One renews at a time, and the others use what it got.
- With `serve --workers`, an account nobody uses is renewed once a week, so it does not end unused.

## When an account stops working

`blokctl connection status` and Studio's `GET /__blok/api/v1/connections` say it in one word:

| State | What it means | What to do |
|---|---|---|
| `ok` | It works. | |
| `not_connected` | Nobody signed in yet, or somebody disconnected it. | `blokctl connection connect <name>` |
| `reconnect` | The consent was withdrawn, or the service ended it. BLOK stopped asking. | Connect it again. |
| `failing` | The last renewal failed. The reason is beside it; BLOK tries again by itself, less often each time. | Read the reason. |
| `expiring`, `expired` | The service gives no way to renew it, and it ends within a week, or ended. | Connect it again. |

A step that needs an account in trouble fails with `account_not_connected`, `account_needs_reconnect` or `account_refused`, which no run
retries, or with `account_unavailable` while the service is away, which a durable run retries. A route answers 503 with the code and a
sentence for the caller, unless its trigger's `errors` gives the code another status. Which account it was, and the command that connects it,
are in the app's log.

A consent withdrawn in the middle of the day shows at once when your node throws `unauthorized` for a 401, as the catalog's do: BLOK
then renews the token instead of waiting for it to end.

## Mistakes to avoid

- **An OAuth client left in Google's "Testing" mode.** Its refresh tokens end after seven days. Publish the client, or make it internal to
  your Workspace.
- **An address that is not registered exactly.** `localhost` and `127.0.0.1` are two addresses to a provider, and so are two ports.
- **A test that needs the account.** `blokctl test` never uses it: give the node a fake `accessToken` in the test file's `"connections"`,
  as for any connection.
- **A new scope.** The person consented to the old ones. Connect again; until then `connection status` lists what is not given.
