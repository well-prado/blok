# One limit for a whole API

`"rateLimits"` in `blok.json` gives a caller one allowance over many routes, and each answer says what is left of it. Use it for
an API that other programs call. For one route that needs its own number (a login, a charge), use
[`rateLimit`](billing.md) on its trigger.

## Example: an API for two kinds of key

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p nodes/v1/keys/verify workflows/v1/orders/list workflows/v1/items/list
```

A node says who the key belongs to. Beside `subject` it may answer `rateLimit`: the `key` whose allowance is spent, and the
`name` of a limit other than the path's. Here every key of a shop spends the shop's allowance, and a public token has one of
its own, by another limit:

```json file=nodes/v1/keys/verify/verify.contract.json
{
  "id": "keys/verify@1",
  "description": "Who a key of this example belongs to.",
  "input": {
    "type": "object",
    "required": ["credential"],
    "properties": { "credential": { "type": "string" } }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["subject", "rateLimit"],
    "properties": {
      "subject": { "type": "string" },
      "rateLimit": {
        "type": "object",
        "additionalProperties": false,
        "required": ["key"],
        "properties": { "key": { "type": "string" }, "name": { "type": "string" } }
      }
    }
  },
  "errors": ["unknown_key"],
  "effects": [],
  "reuse": { "checked": ["db/query@1"], "why": "The example has no table of keys." }
}
```

```js file=nodes/v1/keys/verify/verify.mjs
export default async function execute({ credential }) {
  const [kind, shop] = credential.split("_");
  if (kind === "secret" && shop) return { subject: shop, rateLimit: { key: shop } };
  if (kind === "public" && shop) return { subject: shop, rateLimit: { key: credential, name: "public-token" } };
  throw Object.assign(new Error("No such key."), { code: "unknown_key" });
}
```

Two routes, which say nothing of limits:

```json file=workflows/v1/orders/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/list",
  "description": "The shop's orders.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "GET", "path": "/api/orders", "auth": { "mode": "required", "verify": "keys/verify@1" } }
  },
  "steps": [{ "name": "found", "node": "data/map@1", "inputs": { "orders": [] } }],
  "result": "${found}"
}
```

```json file=workflows/v1/items/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "items/list",
  "description": "The shop's items.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "GET", "path": "/api/items", "auth": { "mode": "required", "verify": "keys/verify@1" } }
  },
  "steps": [{ "name": "found", "node": "data/map@1", "inputs": { "items": [] } }],
  "result": "${found}"
}
```

The limits go in `blok.json`, with the shape of the refusal (the numbers are small so that the example reaches them):

```bash guide-test
jq '. + {
  "rateLimits": {
    "api": { "paths": ["/api/*"], "limit": 3, "refill": 1, "per": "1h", "headers": "x-ratelimit", "shared": true },
    "public-token": { "limit": 1, "per": "1h", "headers": "x-ratelimit", "shared": true }
  },
  "defaults": {
    "errorBody": [{ "prefix": "/api/", "body": { "error": "${message}" }, "codes": {
      "rate_limited": {
        "contentType": "application/problem+json",
        "body": { "title": "Too many requests", "limit": "${limit}", "reset": "${reset}" }
      }
    } }]
  }
}' blok.json > next.json && mv next.json blok.json
blokctl check
```

Call it. Both routes spend the shop's three:

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
left() { curl -s -o body.json -w '%{http_code} %header{x-ratelimit-remaining}\n' -H "authorization: Bearer $1" "http://127.0.0.1:3000$2"; }
test "$(left secret_acme /api/orders)" = "200 2"
test "$(left secret_acme /api/items)" = "200 1"
test "$(left secret_acme /api/orders)" = "200 0"
test "$(left secret_acme /api/items)" = "429 0"
jq -e '.title == "Too many requests" and .limit == 3' body.json
# Another shop, and a public token, have their own.
test "$(left secret_other /api/orders)" = "200 2"
test "$(left public_acme /api/orders)" = "200 0"
# So does whoever asks for a path that does not exist, or with a key that does not.
test "$(left secret_acme /api/nothing)" = "404 2"
test "$(left stolen /api/orders)" = "401 2"
```

## A limit

| Field | |
|---|---|
| `paths` | Whose requests spend it: a path, `/api/runs/:id` (`:id` is one segment) or `/api/*` (all under it). Without it, only a `verify` node picks this limit, by its name. |
| `except` | Paths among them that do not. |
| `limit` | The most requests a caller may send at once. |
| `refill` | How many come back every `per`, together. Without it the whole `limit` is back at each `per` of the clock: `1m` at the start of each minute. |
| `per` | `10s`, `1m`, `12h`. |
| `headers` | The start of the names: `x-ratelimit` gives `x-ratelimit-limit`, `-remaining` and `-reset` (unix milliseconds) on each counted answer, errors too. |
| `shared` | Count in the project database, for all replicas together. Without it each replica counts alone. |

A request spends one limit. When several take its path, the one that names it most closely counts, and a route with a `rateLimit`
of its own keeps only that one.

## Whose allowance

1. The `key` of the `verify` node's `rateLimit`, when it gives one.
2. The caller's subject.
3. A key that no `verify` node knew: itself, by its hash. That is a wrong key, answered 401 up to the limit and then 429, and any
   key on a path no route has, where no node is asked.
4. No key at all: the address, on an open route and on a path no route has.

A 401 for a request without any key is not counted and has no headers. Neither is a file of `public/`.

## Pitfalls

- **More than one replica: set `"shared": true`.** Without it, two replicas let through twice the limit. Requests of one
  caller that arrive together are counted by one statement on the database; if the database does not answer, each replica counts alone for that while.
- **A path of its own limit leaves the others.** With `/api/*` and `/api/exports`, a call to `/api/exports` spends only the second.
- **MCP tools are not covered.** They take a `rateLimit` in their [trigger](mcp.md).
- **Behind a proxy, addresses come from `X-Forwarded-For`**, only when the proxy is on a private network.

## More

- [ADR 0070: one limit for many routes](../architecture/adr-0070-one-limit-for-many-routes.md),
  [ADR 0028: idempotency and rate limits](../architecture/adr-0028-http-idempotency-and-rate-limits.md)
- [Auth](auth.md#callers-with-an-api-key): the `verify` node
