# Connections and secrets

A connection is a named set of secret fields: a Stripe key, an SMTP login, the address of another database. Your code and your
workflows only ever hold its name. BLOK gives the fields to the step that needs them, at the moment it runs.

| You have | Use |
|---|---|
| A key or a password of the app's own | A connection, as below. |
| An account people sign in to, whose token ends (Gmail, HubSpot, Outlook) | [Connected accounts](connected-accounts.md): BLOK renews the token. |
| A key that belongs to each of your customers | [A connection for each customer](customer-connections.md). |
| A value that is not secret, such as an address | `"env"` in blok.json, read as `${env.NAME}`. |

## Example: a step that signs with a secret

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl connection add secret --name receipts --field secret=a-secret-only-this-machine-has
blokctl connection list | tee list.txt
grep receipts list.txt && ! grep a-secret-only list.txt
```

`add` takes a provider (a word that says what it is), a name you choose, and the fields. They go to `.blok/connections.secret.json`, which Git
ignores. `list` never shows a value.

A node says in its contract which connections it needs, each under a *handle*. The built-in `crypto/hmac@1` calls its own `key`. A step's
`connect` says which of your connections fills it:

```json file=workflows/v1/receipts/sign/sign.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "receipts/sign",
  "description": "Signs a receipt number, so that anybody who has the secret can check it.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/receipts/sign",
      "errors": { "key_missing": 500 },
      "body": {
        "type": "object",
        "additionalProperties": false,
        "required": ["number"],
        "properties": { "number": { "type": "string", "minLength": 1 } }
      }
    }
  },
  "steps": [
    {
      "name": "signed",
      "node": "crypto/hmac@1",
      "connect": { "key": "receipts" },
      "inputs": { "value": "${request.body.number}" }
    }
  ],
  "result": "${signed}"
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
APP=$!
curl -s --retry 30 --retry-connrefused --retry-delay 1 -o /dev/null http://localhost:3000/health
curl -sf -X POST http://localhost:3000/receipts/sign -H 'content-type: application/json' -d '{"number": "A-1042"}' | tee signed.json
test "$(grep -c a-secret-only dev.log)" = 0       # the value is in no log line
kill $APP && wait $APP || true
```

Without `connect`, the handle looks for a connection of the same name: a node whose handle is `stripe` uses your connection `stripe`.

## When it may not be there

A step whose connection does not exist fails with `missing_connection`. When that is an answer and not a mistake, such as a feature
this install has not set up, the step's [`"catch"`](workflows.md#when-a-step-fails) takes it, and the run goes on:

```json
{ "name": "key", "node": "push/key@1", "connect": { "push": "push" }, "inputs": {},
  "catch": { "as": "off", "codes": ["missing_connection"] } }
```

`${off} == null` then says whether the feature is on. The node does not list the code in its `errors`.

## In a node of yours

Declare the handle, and read the fields from `ctx.connections`:

```json
{ "connections": { "psp": { "provider": "stripe" } } }
```

```js
export default async function execute(input, ctx) {
  const { apiKey } = ctx.connections.psp;
  // ...
}
```

Never read `process.env` or `os.environ` in a handler. BLOK takes its own secrets out of a worker's environment, and a secret read there is
one that `blokctl check`, the tests and Studio know nothing about.

In a test, give the node made-up fields in the test file's `"connections"`. `blokctl test` never opens your real ones.

## In production

`blokctl serve` reads the same connections from the environment. Use your platform's secrets for them:

| Variable | Holds |
|---|---|
| `BLOK_CONNECTIONS_JSON` | All of them in one JSON: `{"receipts":{"secret":"..."},"stripe":{"apiKey":"..."}}` |
| `BLOK_CONN_<NAME>__<FIELD>` | One field: `BLOK_CONN_STRIPE__API_KEY` is `apiKey` of `stripe`, and `BLOK_CONN_MY_DB__URL` is `url` of `my-db`. |

```bash guide-test
export BLOK_CONN_RECEIPTS__SECRET=another-secret-for-production
blokctl serve --port 3000 > serve.log 2>&1 &
APP=$!
curl -s --retry 30 --retry-connrefused --retry-delay 1 -o /dev/null http://localhost:3000/ready
curl -sf -X POST http://localhost:3000/receipts/sign -H 'content-type: application/json' -d '{"number": "A-1042"}' > in-production.json
! cmp signed.json in-production.json
kill $APP && wait $APP || true
unset BLOK_CONN_RECEIPTS__SECRET
```

The variables win over the file. The image never holds the file: `blokctl deploy init` leaves it out in `.dockerignore`.

On BLOK Cloud, write the published app's connections in `.blok/connections.cloud.secret.json`, with the same shape, and `blokctl cloud deploy`
seals them on your computer before they leave it. You can also type them in the panel, which lists what the app declares and what is still
missing ([BLOK Cloud](blok-cloud.md)).

## Change a secret without a restart

With connections in variables, a new value needs a restart. Keep them in the app's own database instead, sealed, and a new value
reaches every replica within a minute:

```json
{ "connections": { "store": "db" } }
```

```bash guide-test
node -e '
const fs = require("fs");
const app = JSON.parse(fs.readFileSync("blok.json", "utf8"));
app.connections = { store: "db" };
fs.writeFileSync("blok.json", JSON.stringify(app, null, 2) + "\n");
'
echo '{"secret":"first-secret"}' | blokctl connection rotate receipts --from - --by ana
echo '{"secret":"second-secret"}' | blokctl connection rotate receipts --from - --by ana --grace 24h
blokctl connection versions receipts | tee versions.txt
grep active versions.txt && grep retiring versions.txt
blokctl connection audit --verify
```

- `serve` needs `BLOK_SECRETS_KEY`, the same on every replica: `openssl rand -base64 32`. On your computer `blokctl` makes a key of its own.
  Keep a copy apart from the database's backups, because nobody can read the values without it
  ([when the key is lost](../architecture/connection-stores.md#when-the-key-is-lost)).
- The version before stays `retiring` for `--grace`, so a run that began with the old secret ends with it. After that, revoke it at the service.
- `blokctl connection audit` says who wrote each version and which run and step read it. `--verify` fails when a line was changed or taken out.
- A connection the database does not have still comes from the variables, so you can move them one by one.

## Seal the file on your computer

`.blok/connections.secret.json` is plain JSON that only you can read. To keep it encrypted, with the key outside the project:

```bash guide-test
blokctl connection seal
test "$(grep -c a-secret-only .blok/connections.secret.json)" = 0
blokctl connection list | grep receipts
blokctl connection unseal
```

## Mistakes to avoid

- **A secret in `blok.json`, a workflow, `env` or the Dockerfile.** They go to Git and to the image.
- **A secret as a step's input.** Inputs are kept with the run. A connection is not: it is given to the node beside them.
- **One key for everything.** Name a connection for what it is for (`receipts`, not `key`), and use another in production.
- **A test key in production by accident.** `blokctl connection status` lists what the app would use and never shows a value.

## Reference

- [CLI: `blokctl connection`](../reference/cli.md#blokctl-connection), [blok.json `connections`](../reference/blok-json.md)
- [How the stores, the versions and the read log work](../architecture/connection-stores.md)
- [Calling an outside service](outside-services.md) with `http/request@1`, whose connection holds the headers to send
