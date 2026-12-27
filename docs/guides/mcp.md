# MCP: workflows as tools for AI agents

The [Model Context Protocol](https://modelcontextprotocol.io) (MCP) is how AI
agents (Claude, IDE assistants, your own agent) discover and call tools. A BLOK
app with tools serves MCP at `POST /mcp`: a workflow with an `mcp` trigger becomes a
tool, with a name, a description the agent reads, and an input schema BLOK
derives from what the workflow reads in `${request.body.*}` and the contracts of
its nodes. The same checks as an HTTP route apply: auth, rate limits, the
contracts' validation, and idempotency for tools that move money.

## The trigger

```json
"trigger": {
  "mcp": {
    "tool": "convert_money",
    "description": "What the tool does, when to use it and what it answers.",
    "auth": { "mode": "optional" },
    "rateLimit": { "limit": 60, "per": "1m" },
    "idempotent": false
  }
}
```

| Field | Meaning |
|---|---|
| `tool` | The tool's name, one of its own in its server; by default taken from the workflow id (`workflows/convert-money@1` is `convert_money`). |
| `description` | What the agent reads to decide when to call it. Write it for a reader who sees nothing else. |
| `title` | The tool's name for people. |
| `annotations` | Hints a client uses to decide when to ask the person: `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`. They guard nothing. |
| `body` | The JSON schema of the arguments, with a `description` for each. Without it, one is made of what the steps read. Arguments it refuses come back as a tool error, with no run. |
| `auth` | `optional` or `required`, as on an http route; the agent sends `Authorization: Bearer ...`. |
| `rateLimit` | Calls per caller; a call over it gets JSON-RPC error `-32029` with `data.retryAfter`. |
| `idempotent` | `true` for a tool that moves money: the same caller with the same arguments gets the same run. |

A tool's workflow reads its arguments as `${request.body.*}` and may read
`${request.headers.*}` (an API key you check yourself); it never reads `query`
or `params`.

## Example: two tools

```bash guide-test
blokctl init kb --runtimes runtime.nodejs
cd kb
```

A public tool built on the built-in `money/convert@1` node:

```json file=workflows/v1/convert-money/convert-money.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "convert-money",
  "description": "Converts an amount in cents between currencies at a given rate.",
  "version": "1.0.0",
  "trigger": {
    "mcp": {
      "tool": "convert_money",
      "description": "Converts amountCents from one ISO 4217 currency to another at the given rate (units of `to` for one unit of `from`, as decimal text like \"5.43\"). Answers the converted amount in cents.",
      "auth": { "mode": "optional" },
      "rateLimit": { "limit": 60, "per": "1m" }
    }
  },
  "steps": [
    {
      "name": "converted",
      "node": "money/convert@1",
      "inputs": {
        "amount": "${request.body.amountCents}",
        "from": "${request.body.from}",
        "to": "${request.body.to}",
        "rate": "${request.body.rate}"
      }
    }
  ],
  "result": "${converted}"
}
```

And a tool only a signed-in caller may use, which answers who is calling:

```json file=workflows/v1/whoami/whoami.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "whoami",
  "description": "Answers the signed-in caller's id.",
  "version": "1.0.0",
  "trigger": {
    "mcp": {
      "tool": "whoami",
      "description": "Answers the id of the user the agent acts for.",
      "auth": { "mode": "required" }
    }
  },
  "steps": [
    { "name": "me", "node": "data/map@1", "inputs": { "value": { "user": "${auth.subject}" } } }
  ],
  "result": "${me.value}"
}
```

Start the app and talk MCP to it with `curl`, as an agent would: `initialize`,
then `tools/list`, then `tools/call`.

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

mcp() { curl -s http://127.0.0.1:3000/mcp -H 'content-type: application/json' "$@"; }

mcp -d '{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "curl", "version": "1"}}}' \
  | grep '"serverInfo":{"name":"kb"'

mcp -d '{"jsonrpc": "2.0", "id": 2, "method": "tools/list"}' | jq -r '.result.tools[].name' | sort | tr '\n' ' ' \
  | grep 'convert_money whoami'

mcp -d '{"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "convert_money", "arguments": {"amountCents": 1000, "from": "USD", "to": "BRL", "rate": "5.43"}}}' \
  | jq -r '.result.content[0].text' | grep '"amount":5430'
```

`tools/list` shows each tool's `inputSchema`, built from the steps' inputs: here
`amountCents` is an integer and `from`/`to` must match `^[A-Z]{3}$`, because
`money/convert@1` says so. A call that breaks it comes back as a tool error the
agent can read and correct, with `isError: true`:

```bash guide-test
mcp -d '{"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "convert_money", "arguments": {"amountCents": 1000, "from": "dollars", "to": "BRL", "rate": "5.43"}}}' \
  | jq -e '.result.isError'
```

The `whoami` tool needs a token. Under `blokctl dev`, `Bearer dev:<user>` is one:

```bash guide-test
mcp -d '{"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "whoami", "arguments": {}}}' \
  | grep -i 'error'
mcp -H 'authorization: Bearer dev:ana' \
  -d '{"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "whoami", "arguments": {}}}' \
  | jq -r '.result.content[0].text' | grep '"user":"ana"'
kill %1
```

## A text, or a refusal in your own words

A tool answers the JSON of its `result`. For a text, or to tell the agent what to
do about a call that cannot be answered, use the answer a route would give:

```json
"result": { "$http": { "status": "${found.status}", "rawText": "${found.text}" } }
```

A status of 400 or more marks the answer `isError: true`. A `fail` entry does too, with
its code and message as JSON.

## A server agents sign in to

By default a refused call is a JSON-RPC error with status 200, and `tools/list` shows
the tools to anyone. For a server on the internet, `blok.json` says who may talk to it:

```json
"mcp": {
  "enabled": "${env.MCP_SERVER_ENABLED}",
  "title": "Knowledge base",
  "instructions": "Look things up before you answer. Never guess an id.",
  "auth": { "mode": "required", "verify": "tokens/verify@1" },
  "resourceMetadata": "/.well-known/oauth-protected-resource/mcp"
}
```

| Field | Meaning |
|---|---|
| `enabled` | `false`, or a variable that is not `true` or `1`, answers 404 on `/mcp`. When absent, `/mcp` answers in an app with a tool. A variable is listed in blok.json `env`. |
| `name`, `title`, `version`, `instructions` | What the server says of itself. The client puts `instructions` in the model's context. |
| `auth` | Checked on every message, `initialize` and `tools/list` too. A tool without `auth` takes it; one with an `auth` but no `verify` keeps the caller found here and adds its own `scopes`, `roles` or `access`. |
| `resourceMetadata` | Where a client learns how to sign in: a path of the app or a URL. |

With `auth` or `resourceMetadata`, a caller who is not signed in gets HTTP 401 with
`WWW-Authenticate: Bearer resource_metadata="https://..."`, and one whose token lacks a scope
gets 403 with `error="insufficient_scope"`. That is what makes a client such as Claude Code
start the OAuth sign-in. In the example app:

```bash guide-test
jq '. + { "mcp": { "title": "Knowledge base", "auth": { "mode": "required" },
  "resourceMetadata": "/.well-known/oauth-protected-resource/mcp" } }' blok.json > next.json && mv next.json blok.json
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

mcp -i -d '{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}' > refused.txt
grep '401 Unauthorized' refused.txt
grep -i 'www-authenticate: Bearer resource_metadata="http://127.0.0.1:3000/.well-known/oauth-protected-resource/mcp"' refused.txt
mcp -H 'authorization: Bearer dev:ana' -d '{"jsonrpc": "2.0", "id": 2, "method": "tools/list"}' \
  | jq -e '.result.tools | length == 2'
kill $!; wait
```

The sign-in itself is routes of yours: the two documents a client reads
(`/.well-known/oauth-protected-resource/mcp`, naming the authorization server, and that
server's `/.well-known/oauth-authorization-server`) and its `register`, `authorize` and
`token` endpoints, or an identity provider you already have. `verify` then takes the access
tokens. A path in `resourceMetadata` is completed with the `Host` the client asked for, so give
a whole URL behind a proxy that changes it.

## A second server

An app may have tools for its customers and tools for its operators. `tools/list` shows
every tool of a server to whoever may talk to that server, so give the operators' tools a server of
their own, with a path and an `auth` of its own, in blok.json `mcp.servers`:

```bash guide-test
jq 'del(.mcp) + { "mcp": { "servers": { "admin": { "path": "/admin/mcp", "title": "Operators",
  "auth": { "mode": "required", "roles": ["admin"] } } } } }' blok.json > next.json && mv next.json blok.json
```

A tool says which server has it with `"server"`. One that names no server is on `/mcp`, and one that
names a server blok.json does not have stops the app from loading:

```json file=workflows/v1/count-users/count-users.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "count-users",
  "description": "Answers how many users the app has.",
  "version": "1.0.0",
  "trigger": {
    "mcp": { "server": "admin", "tool": "count_users", "description": "Answers how many users the app has." }
  },
  "steps": [
    { "name": "counted", "node": "data/map@1", "inputs": { "value": { "users": 3 } } }
  ],
  "result": "${counted.value}"
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

admin() { curl -s http://127.0.0.1:3000/admin/mcp -H 'content-type: application/json' "$@"; }
list='{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}'
call='{"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "count_users", "arguments": {}}}'

mcp -d "$list" | jq -r '.result.tools[].name' | sort | tr '\n' ' ' | grep -x 'convert_money whoami '
mcp -d "$call" | jq -r '.error.message' | grep 'Unknown MCP tool'
admin -o /dev/null -w '%{http_code}' -d "$list" | grep 401
admin -H 'authorization: Bearer dev:ana' -d "$list" | jq -r '.result.tools[].name' | grep -x count_users
admin -H 'authorization: Bearer dev:ana' -d "$call" | jq -r '.result.content[0].text' | grep '"users":3'
kill $!
```

(Every user of `blokctl dev` has the role `admin`; in production the token says so.) Each server
takes the fields of the table above. Neither lists nor calls the other's tools.

## Connecting an agent

Point any MCP client that speaks the streamable HTTP transport at
`http://127.0.0.1:3000/mcp` (or your deployed URL). For Claude Code:

```bash
claude mcp add --transport http kb http://127.0.0.1:3000/mcp
```

In production, give the agent a real token (`--header "Authorization: Bearer <jwt>"`)
for tools with `auth`, exactly as for HTTP routes (see the [auth guide](auth.md)). On a server
that has a sign-in, leave the header out and run `claude mcp login kb`.

## A tool that moves money

Set `"idempotent": true`: a repeated call with the same arguments from the same
caller returns the first run's answer instead of running again (agents retry).
A run that waits or retries answers `{"status", "runId"}` instead of an error.
Pair it with `rateLimit`, and give the node an idempotency key for the payment
provider (`ctx.stepKey`; see the [billing guide](billing.md)).

## Agents that write BLOK code

`blokctl init` also writes `AGENTS.md` and `CLAUDE.md` into the project: the
rules a coding agent should follow (folder layout, closed contracts, reuse
before writing a node). `blokctl upgrade` keeps them current. They are for
agents; these guides are for you.

## Pitfalls

- **Write descriptions for the agent.** Say what the tool does, its units
  (cents, ISO codes), and what it answers. The agent sees nothing else.
- **Every tool is callable by anyone who reaches `/mcp`** unless its `auth`
  or blok.json `mcp.auth` says otherwise; treat a tool like a public route.
- **Keep tools small and specific.** One tool per action, as one node per
  operation; an agent picks better from clear, narrow tools.
- **Tools read `request.body` and `request.headers` only.** A workflow that also
  serves an http route with `:params` needs a separate tool workflow.
- **Rate-limit every tool.** Agents loop.

## Reference

- [ADR 0028: idempotency and rate limits](../architecture/adr-0028-http-idempotency-and-rate-limits.md),
  [trigger system](../history/architecture/trigger-system.md),
  [security model](../history/architecture/security-model.md),
  [agent harness](../history/architecture/agent-harness/README.md)
- [workflow reference](../reference/workflow.md), [CLI reference](../reference/cli.md),
  [versioning](../releases/versioning.md)
