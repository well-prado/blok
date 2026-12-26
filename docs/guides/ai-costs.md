# What AI costs

BLOK adds up the tokens of every call to a model, by day, run, workflow, node, model and connection. Give it the prices and it shows money.
Give it a limit and it stops before the next call once the money is spent.

There is nothing to turn on. A node counts when its input names a `model` and its output has a `usage` with the tokens, as every
model node of the catalog has (`openai/chat@1`, `anthropic/message@2`, `gemini/generate@1` and the others).

## Example

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p nodes/v1/models/ask workflows/v1/support/answer
```

This node stands in for a real one, so the guide costs nothing to run. In your app it is `blokctl add connector openai`:

```json file=nodes/v1/models/ask/ask.contract.json
{
  "id": "models/ask@1",
  "description": "Asks a pretend model.",
  "input": {
    "type": "object",
    "properties": { "model": { "type": "string" }, "question": { "type": "string" } },
    "required": ["model", "question"],
    "additionalProperties": false
  },
  "output": {
    "type": "object",
    "properties": {
      "text": { "type": "string" },
      "usage": {
        "type": "object",
        "properties": { "input": { "type": "integer" }, "output": { "type": "integer" } },
        "required": ["input", "output"],
        "additionalProperties": false
      }
    },
    "required": ["text", "usage"],
    "additionalProperties": false
  },
  "errors": [],
  "effects": []
}
```

```js file=nodes/v1/models/ask/ask.mjs
export default async function execute() {
  return { text: "Open until six.", usage: { input: 1000, output: 200 } };
}
```

```json file=workflows/v1/support/answer/answer.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "support/answer",
  "description": "Answers a customer's question.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/support/answer",
      "body": {
        "type": "object",
        "properties": { "question": { "type": "string", "maxLength": 2000 } },
        "required": ["question"]
      }
    }
  },
  "steps": [
    {
      "name": "reply",
      "node": "models/ask@1",
      "inputs": { "model": "small-1", "question": "${request.body.question}" }
    }
  ],
  "result": { "text": "${reply.text}" }
}
```

The prices are for a million tokens, copied from your provider's page. The limit here is small, to see it work:

```bash guide-test
node -e '
const fs = require("fs");
const app = JSON.parse(fs.readFileSync("blok.json"));
app.ai = {
  prices: { "small-*": [{ since: "2026-01-01", input: 1, output: 10 }] },
  limits: { support: { workflows: ["support/*"], perMonth: 0.005 } },
};
fs.writeFileSync("blok.json", JSON.stringify(app, null, 2));'
blokctl check

blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
ask() { curl -s -X POST http://127.0.0.1:3000/support/answer -H 'content-type: application/json' -d '{"question":"Until when?"}'; }

ask | grep -q 'Open until six'
ask | grep -q 'Open until six'
ask | grep 'budget_exceeded'
curl -s http://127.0.0.1:3000/__blok/api/v1/ai/usage | grep '"costNanos":6000000'
kill %1
```

Each answer costs 0.003, so two passed the limit of 0.005 and the third was not made:

> The AI limit "support" (blok.json ai.limits) is spent: 0.006 of 0.005 this month. It starts again on 2027-01-01. Nothing was sent.

## Prices

```json
{
  "ai": {
    "prices": {
      "gpt-x": [
        { "since": "2027-02-01", "input": 1, "output": 8 },
        { "since": "2026-12-01", "input": 1.25, "output": 10, "cacheRead": 0.125 }
      ],
      "claude-x-*": [{ "since": "2026-12-01", "input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75 }]
    }
  }
}
```

| | |
|---|---|
| The name | The model as the provider answers it or as the step names it. A `*` at the end takes every name that begins so, and the longest one wins. |
| `since` | The first day (UTC) of the price. When it changes, add a line: the days before keep the old one. |
| `input`, `output` | Money for a million tokens, in the currency you think in. Limits use the same one. |
| `cacheRead`, `cacheWrite` | For tokens a provider bills as cached. The price of `input` when absent. |

A model without a price shows its tokens, and `unpricedCalls` says how many calls the cost leaves out. BLOK has no prices of its own, since
they change and depend on your contract.

## Limits

| `limits.<name>` | |
|---|---|
| `workflows` | Whose runs count: `support/answer`, or `support/*`. Every workflow when absent. |
| `perMonth` | The most they spend in a calendar month (UTC). |
| `warnAt` | From which share on the log warns, once a month in each process: `0.8` when absent. |

- **A spent limit fails the step** with `budget_exceeded` (503), before anything is sent. It is not tried again. To answer something else, take
  it with the step's `catch`.
- **A model without a price fails with `ai_price_missing`** when a limit counts the workflow. A limit that cannot count protects nothing.
- **Every replica spends from the same limit.** Calls already on their way when it is reached still end, so the month may close a little above it.
- **The run's workflow counts**, not the one it calls as a step.
- **While the database does not answer, calls go on uncounted**, and the log says so.

## Where to see it

- **By day:** `GET /__blok/api/v1/ai/usage?from=2026-12-01&to=2026-12-31` gives a line for each day, workflow, node, model and connection, and what is left
  of each limit. `costNanos` is in billionths: `6000000` is 0.006.
- **By run:** `GET /__blok/api/v1/runs/<id>` has `ai`, a line for each model.
- **In metrics:** `ai_tokens` (by `kind`: `input`, `output`, `cache_read`, `cache_write`), `ai_cost` and `ai_limit_used` (a share, from 0 to 1),
  with [`obs add metrics`](observability.md). An alert on `ai_limit_used > 0.8` tells you before it stops.
- **In a workflow:** `ai/cost@1` takes a `model` and a `usage` and gives `costNanos`, to keep a sum of your own, such as one conversation's.

A call that failed says no usage, so it is not in the sum even if the provider bills it. Runs keep theirs for 32 days, and days for 400.
