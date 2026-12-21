# MCP: workflows as tools for AI agents

The [Model Context Protocol](https://modelcontextprotocol.io) (MCP) is how AI
agents (Claude, IDE assistants, your own agent) discover and call tools. Every
BLOK app serves MCP at `POST /mcp`: a workflow with an `mcp` trigger becomes a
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
| `tool` | The tool's name; by default taken from the workflow id (`workflows/convert-money@1` is `convert_money`). |
| `description` | What the agent reads to decide when to call it. Write it for a reader who sees nothing else. |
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
  "name": "ConvertMoney",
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
  "name": "WhoAmI",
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

## Connecting an agent

Point any MCP client that speaks the streamable HTTP transport at
`http://127.0.0.1:3000/mcp` (or your deployed URL). For Claude Code:

```bash
claude mcp add --transport http kb http://127.0.0.1:3000/mcp
```

In production, give the agent a real token (`--header "Authorization: Bearer <jwt>"`)
for tools with `auth`, exactly as for HTTP routes (see the [auth guide](auth.md)).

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
  says otherwise; treat a tool like a public route.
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
