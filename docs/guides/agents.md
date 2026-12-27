# An AI agent

`@blok/agent` gives an app an agent: it remembers the conversation, uses your workflows as tools, asks a person before the ones you choose, and stops at the
limits you set. An answer is one step of a workflow, so it survives a deploy or a crash and repeats no tool that ended.

## Commands and files

```bash
blokctl add connector openai             # the model
blokctl add block @blok/agent --db openai
blokctl add block @blok/mail --db resend # these two only when a tool asks a person
blokctl add block @blok/approvals --db sql
```

`--db` is the provider: `openai`, `anthropic`, `gemini`, `openrouter`, `groq`, `mistral`, `deepseek`, `xai`, `qwen`, `azure-openai`, `bedrock` or `ollama`.
For another one, change the node of the step `reply` in `workflows/agents/turn`; any chat node of the catalog fits.

| Path | What it is |
|---|---|
| `workflows/agents/answer@1` | The step you call: what the person said goes in, the answer comes out. |
| `GET /agents/conversations/:id?after=<seq>` | What both said, for the signed-in person. It waits for the answer when there is nothing new. |
| `DELETE /agents/conversations/:id` | Forgets a conversation. |
| `workflows/agents/turn@1`, `workflows/agents/call@1` | One turn of the model, and one tool call. You need not touch them. |

Run it with workers: `blokctl dev --workers`, `blokctl serve --workers`.

## Example: an agent that looks up orders and gives refunds

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl add block @blok/mail --db resend
blokctl add block @blok/approvals --db sql
blokctl add block @blok/agent --db openai
mkdir -p nodes/v1/openai/chat queries/orders workflows/v1/orders/find workflows/v1/orders/refund workflows/v1/support/ask
```

This node stands in for the model, so the guide costs nothing to run. In your app it is `blokctl add connector openai`:

```json file=nodes/v1/openai/chat/chat.contract.json
{
  "id": "openai/chat@1",
  "implements": "llm/chat@1",
  "description": "A pretend model.",
  "input": {
    "type": "object",
    "properties": {
      "model": {
        "type": "string"
      },
      "system": {
        "type": "string"
      },
      "messages": {
        "type": "array",
        "items": {
          "type": "object"
        }
      },
      "maxTokens": {
        "type": "integer"
      },
      "tools": {
        "type": "array",
        "items": {
          "type": "object"
        }
      }
    },
    "required": [
      "model",
      "messages"
    ],
    "additionalProperties": true
  },
  "output": {
    "type": "object",
    "properties": {
      "text": {
        "type": "string"
      },
      "toolCalls": {
        "type": "array",
        "items": {
          "type": "object",
          "properties": {
            "id": {
              "type": "string"
            },
            "name": {
              "type": "string"
            },
            "input": {}
          },
          "required": [
            "id",
            "name",
            "input"
          ],
          "additionalProperties": false
        }
      },
      "stopReason": {
        "type": "string"
      },
      "usage": {
        "type": "object",
        "properties": {
          "input": {
            "type": "integer"
          },
          "output": {
            "type": "integer"
          }
        },
        "required": [
          "input",
          "output"
        ],
        "additionalProperties": false
      }
    },
    "required": [
      "text",
      "stopReason",
      "usage"
    ],
    "additionalProperties": false
  },
  "errors": [
    "invalid_input",
    "rate_limited"
  ],
  "retryable": [
    "rate_limited"
  ],
  "reuse": {
    "checked": [
      "catalog: openai"
    ],
    "why": "A model that costs nothing, for tests."
  }
}
```

```js file=nodes/v1/openai/chat/chat.mjs
// Looks the order up, asks for the refund, then says what came back.
export default function execute({ messages, tools }) {
  const usage = { input: 100, output: 10 };
  const last = messages.findLastIndex((message) => message.role === "user");
  const heard = messages.slice(last).filter((message) => message.role === "tool");
  const call = (name, input) => ({ text: "", toolCalls: [{ id: `call_${heard.length}`, name, input }], stopReason: "tool_use", usage });
  if (heard.length === 0) return call(tools[0].name, { order: "A7" });
  if (heard.length === 1) return call(tools[1].name, { order: "A7", cents: 900 });
  return { text: `Done: ${heard[1].content}`, stopReason: "end", usage };
}
```

```sql file=migrations/0003_orders.sql
CREATE TABLE orders (id TEXT PRIMARY KEY, customer TEXT NOT NULL, cents INTEGER NOT NULL, refunded INTEGER NOT NULL DEFAULT 0);
INSERT INTO orders (id, customer, cents) VALUES ('A7', 'rui', 5000);
```

```sql file=queries/orders/find.sql
SELECT id, cents, refunded FROM orders WHERE id = :order AND customer = :customer
```

```sql file=queries/orders/refund.sql
UPDATE orders SET refunded = refunded + :cents WHERE id = :order AND customer = :customer RETURNING id, refunded
```

A tool is a workflow with no trigger. The model reads its `description` and its `input`:

```json file=workflows/v1/orders/find/find.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/find",
  "description": "Finds an order of the customer: its price and what was refunded, in cents.",
  "version": "1.0.0",
  "input": {
    "type": "object",
    "required": ["order", "customer"],
    "additionalProperties": false,
    "properties": { "order": { "type": "string", "description": "The order's number, such as A7." }, "customer": { "type": "string" } }
  },
  "steps": [
    { "name": "found", "node": "db/query@1", "inputs": { "query": "orders/find", "params": { "order": "${request.body.order}", "customer": "${request.body.customer}" } } }
  ],
  "result": { "orders": "${found.rows}" }
}
```

```json file=workflows/v1/orders/refund/refund.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/refund",
  "description": "Gives back money of an order.",
  "version": "1.0.0",
  "input": {
    "type": "object",
    "required": ["order", "cents", "customer"],
    "additionalProperties": false,
    "properties": { "order": { "type": "string" }, "cents": { "type": "integer", "minimum": 1 }, "customer": { "type": "string" } }
  },
  "steps": [
    {
      "name": "refunded",
      "node": "db/write@1",
      "inputs": { "query": "orders/refund", "params": { "order": "${request.body.order}", "cents": "${request.body.cents}", "customer": "${request.body.customer}" } }
    },
    { "fail": "order_unknown", "message": "There is no such order.", "if": "${refunded.rows.0} == null" }
  ],
  "result": { "refunded": "${refunded.rows.0.refunded}" }
}
```

The agent is one step of a route:

```json file=workflows/v1/support/ask/ask.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "support/ask",
  "description": "A customer writes to the support agent.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/support",
      "auth": { "mode": "required" },
      "body": {
        "type": "object",
        "required": ["conversation", "text"],
        "properties": { "conversation": { "type": "string", "minLength": 1 }, "text": { "type": "string", "minLength": 1 } }
      },
      "errors": { "invalid_input": 400, "not_found": 404, "busy": 409, "child_failed": 500, "rate_limited": 503 }
    }
  },
  "steps": [
    {
      "name": "reply",
      "node": "workflows/agents/answer@1",
      "inputs": {
        "agent": "support",
        "conversation": "${request.body.conversation}",
        "owner": "${auth.subject}",
        "text": "${request.body.text}",
        "model": "gpt-5-mini",
        "instructions": "You help the customers of a shop. Be short.",
        "tools": [
          { "workflow": "workflows/orders/find@1", "with": { "customer": "${auth.subject}" } },
          { "workflow": "workflows/orders/refund@1", "with": { "customer": "${auth.subject}" }, "use": "ask" }
        ],
        "approval": { "approvers": [{ "id": "ana", "name": "Ana", "email": "ana@example.com" }], "expiresIn": "1d" }
      }
    }
  ],
  "result": "${reply}"
}
```

`with` fills `customer` with who signed in. The model never sees that field and cannot change it, so nobody talks it into another person's order.

```bash guide-test
export BLOK_PUBLIC_APP_URL=http://127.0.0.1:3000
blokctl check
blokctl dev --port 3000 --workers > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -sf http://127.0.0.1:3000/support -H 'authorization: Bearer dev:rui' \
  -H 'content-type: application/json' -d '{"conversation":"c1","text":"Give me 9 back on A7"}'
for i in $(seq 200); do ls .blok/mail-outbox/*.eml > /dev/null 2>&1 && break; sleep 0.1; done
curl -sf http://127.0.0.1:3000/agents/conversations/c1?after=0 -H 'authorization: Bearer dev:rui' | grep '"tool":"orders_refund"'
```

It found the order by itself and now waits for Ana, whose e-mail says which tool, with what. She allows it:

```bash guide-test
link=$(python3 -c "
import email, email.policy, glob, html, re
mail = email.message_from_bytes(open(glob.glob('.blok/mail-outbox/*.eml')[0], 'rb').read(), policy=email.policy.default)
print(html.unescape(re.search(r'href=\"([^\"]+)', mail.get_body(('html',)).get_content()).group(1)))")
curl -sf "${link%%\?*}" --data-urlencode "token=${link##*token=}" -d decision=approve | grep 'Approved by Ana.'

for i in $(seq 200); do
  curl -sf http://127.0.0.1:3000/agents/conversations/c1 -H 'authorization: Bearer dev:rui' > said.json
  grep -q '"status":"idle"' said.json && break
  sleep 0.1
done
grep 'Done: {\\"refunded\\":900}' said.json
kill %1
```

## What the step takes

| Input | |
|---|---|
| `agent` | Its name. A conversation stays with one agent. |
| `conversation` | Any id you choose, such as `whatsapp:5511999990000`; one that does not exist begins. Without it, a new one with an id of its own. |
| `owner` | Whose conversation it is. Nobody else goes on with it or reads it. |
| `text`, `instructions`, `model` | What the person said, who the agent is, and the provider's name of the model. |
| `tools` | See below. |
| `approval` | Who decides on tools with `"use": "ask"`, as [Asking a person](approvals.md) takes it. Without an answer in `expiresIn` (a day) the tool is refused. |
| `guards` | Workflows that check the text, the tools and the answer. See below. |
| `maxTurns` | How many times the model may answer before it must be done: 10. |
| `memory` | How many of the person's last messages it reads, with all that followed them: 10. |
| `maxTokens` | The most one answer of the model may have: 4000. |
| `maxCost` | The most the conversation may cost, at the prices of blok.json `"ai"`. |

It answers `{ answer, conversation, outcome, text, reason, turns, calls, costNanos }`; `calls` is each tool the model asked for, `{ tool, input, status }`. `outcome` is `answered`, `blocked` (a guard), `too_many_turns`, `budget_exceeded` or
`failed`, and `reason` says why there is no text.

An agent with a tool, a guard or a person to wait for sleeps, so its route answers `202` with a `runId`; the client reads `GET /agents/conversations/:id?after=<last seq>`.
A caller that sends its own `conversation` id knows where to look. An answer with none of them comes at once with `200`.

## Tools

| Field | |
|---|---|
| `workflow` | A workflow of the project. |
| `use` | `free` (the default), `ask` (a person first) or `never` (left out). |
| `with` | Fields the app fills. |
| `name`, `description`, `input` | Other words for the model than the workflow's own. |

- Each call is a run of its own, so Studio shows it and `blok_agent_calls` keeps what it was given, who allowed it and how it ended.
- A tool that fails tells the model why, and the model goes on. So write `message` for it to read.
- **Another agent** is a tool like any other: a workflow whose step is `workflows/agents/answer@1`.

### The tools of an MCP server

`blokctl add connector mcp`, connect it, and write two workflows, one that lists and one that runs:

```json
{ "name": "crm/tools", "version": "1.0.0", "description": "The tools of the CRM's MCP server.",
  "steps": [{ "name": "listed", "node": "mcp/list-tools@1", "connect": { "mcp": "mcp" } }],
  "result": { "tools": "${listed.tools}" } }
```

```json
{ "name": "crm/call", "version": "1.0.0", "description": "Runs one tool of the CRM's MCP server.",
  "steps": [
    { "name": "called", "node": "mcp/call-tool@1", "connect": { "mcp": "mcp" },
      "inputs": { "name": "${request.body.name}", "arguments": "${request.body.arguments}" } },
    { "fail": "tool_failed", "message": "${called.text}", "if": "${called.isError} == true" }
  ],
  "result": { "status": "${called.status}", "text": "${called.text}" } }
```

The agent then takes `{ "from": "workflows/crm/tools@1", "call": "workflows/crm/call@1", "use": "ask", "only": ["find_contact"] }`. `only` keeps the tools you want; without it, a
tool the server adds tomorrow is offered too. Leave `"use": "ask"` for a server you do not control. Any other list works the same way: the first workflow answers
`{ "tools": [{ "name", "description", "inputSchema" }] }`, the second gets `{ "name", "arguments" }`.

## Guards

`"guards": { "input": ["workflows/safety/text@1"], "tool": [..], "output": [..] }`. Each is a workflow that gets
`{ stage, text, tool, agent, conversation, owner }` and answers `{ "allowed": true | false, "reason"?, "text"? }`. A `text` takes the place of the one it was given, to
hide a card number for instance. A guard that fails counts as a no. The person sees no answer before the guards of `output` have read it.

## Limits

- One conversation: `maxCost` and `maxTurns`.
- A month: blok.json `"ai": { "limits": { "support": { "workflows": ["agents/*"], "perMonth": 50 } } }`, as [What AI costs](ai-costs.md) says. The agent then ends with
  `budget_exceeded`.
- `blokctl cancel <run id> --reason ".."` stops an answer, and frees the conversation.

## WhatsApp, Telegram, Slack

The route that receives the message starts a workflow of yours with `run/start@1` and `"wait": false`: it calls `workflows/agents/answer@1` with the sender as `conversation` and
`owner`, then sends `${reply.text}` with that service's node. Check the service's signature first, since `owner` is what it says.

## Pitfalls

- **`owner` and `with` come from who signed in**, never from the text.
- **`busy`** means the agent is still answering in that conversation. Show it, or send the text again later.
- **A step that was working when the host died starts again**, as in every durable run. The steps before it do not. Pass `ctx.stepKey` to a service that takes money.
- **A text can still talk the model into using a free tool.** Give `ask` to what spends, deletes or writes to somebody.
- **`maxCost` is read before each turn**, so the last one may pass it a little. It needs the model's price in blok.json `"ai"`.
