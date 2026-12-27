# Is the AI step any good?

A test says whether an answer is exactly right. An AI step is right most of the time, and the question is how often: did the new text help, and is the
cheaper model good enough? `blokctl eval` asks your workflow a list of cases, scores each answer, and compares the scores with the last round's.

## Example

A workflow that puts a message in the right team:

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p nodes/v1/models/ask workflows/v1/ai/classify
```

This node stands in for a model, so the guide costs nothing to run. It only knows what its text (`system`) tells it. In your app it is
`openai/chat@1` or another one of the catalog; `blokctl add recipe ai-steps` brings a real `ai/classify`.

```json file=nodes/v1/models/ask/ask.contract.json
{
  "id": "models/ask@1",
  "description": "Asks a pretend model.",
  "input": {
    "type": "object",
    "properties": { "model": { "type": "string" }, "system": { "type": "string" }, "text": { "type": "string" } },
    "required": ["model", "system", "text"],
    "additionalProperties": false
  },
  "output": {
    "type": "object",
    "properties": {
      "label": { "type": "string" },
      "usage": {
        "type": "object",
        "properties": { "input": { "type": "integer" }, "output": { "type": "integer" } },
        "required": ["input", "output"],
        "additionalProperties": false
      }
    },
    "required": ["label", "usage"],
    "additionalProperties": false
  },
  "errors": [],
  "effects": ["network.read"]
}
```

```js file=nodes/v1/models/ask/ask.mjs
export default async function execute({ system, text }) {
  const billing = system.includes("charges") && /charged|refund/.test(text);
  return { label: billing ? "billing" : "other", usage: { input: 1000, output: 20 } };
}
```

```json file=workflows/v1/ai/classify/classify.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "ai/classify",
  "description": "Puts a message in the team that answers it.",
  "version": "1.0.0",
  "steps": [
    {
      "name": "reply",
      "node": "models/ask@1",
      "inputs": { "model": "small-1", "system": "billing: charges and refunds. other: the rest.", "text": "${request.body.text}" }
    }
  ],
  "result": { "label": "${reply.label}" }
}
```

The cases go beside it. `expected` has the shape of the workflow's result:

```json file=workflows/v1/ai/classify/classify.eval.json
{
  "metrics": { "label": { "equal": "label" } },
  "cases": [
    { "name": "charged twice", "input": { "text": "I was charged twice" }, "expected": { "label": "billing" } },
    { "name": "refund", "input": { "text": "I want a refund" }, "expected": { "label": "billing" } },
    { "name": "hours", "input": { "text": "Are you open today?" }, "expected": { "label": "other" } }
  ]
}
```

Give the model its price in blok.json, ask, then change the text and ask again:

```bash guide-test
node -e '
const fs = require("fs");
const app = JSON.parse(fs.readFileSync("blok.json"));
app.ai = { prices: { "small-*": [{ since: "2026-01-01", input: 1, output: 10 }] } };
fs.writeFileSync("blok.json", JSON.stringify(app, null, 2));'

blokctl eval ai/classify --yes | grep -E 'label +100.0%'
ls evals/ai/classify@1

sleep 1
sed -i.bak 's/billing: charges and refunds. other: the rest./Pick a team./' workflows/v1/ai/classify/classify.json
rm workflows/v1/ai/classify/classify.json.bak
blokctl eval ai/classify --yes --max-drop 0.05 > round.txt 2>&1 && exit 1
grep 'charged twice, label 100.0% to 0.0%' round.txt
```

```
workflows/ai/classify@1: 3 cases, small-1

            score   before   change
  label     33.3%   100.0%    -66.7

  cost 0.0036 (before 0.0036), 3000 tokens in, 60 out
  before is the round of 2026-12-26T21:41:39Z; the workflow changed since

Worse:
  charged twice, label 100.0% to 0.0%: got "other", expected "billing"
  refund, label 100.0% to 0.0%: got "other", expected "billing"

Failed, so the round was not kept:
  label fell 66.7%, more than 5.0%
```

A good round is a file in `evals/`. Commit it: it is what the next one is compared with, and a review shows the answers that changed.

## Scores

Each metric gives a case a score from 0 to 1, and the report shows the average. A metric takes one of these, with the place it reads in the
workflow's result (`label`, `order.items.0`, or `""` for all of it):

| | The score |
|---|---|
| `"equal": "label"` | 1 when the value is the expected one. |
| `"similar": "text"` | How close two texts are, by the characters to change. For names and short texts: two good summaries can be far apart. |
| `"fields": "order"` | The share of the expected object's fields that are right. |
| `"called": "calls"` | The tools an agent called against the expected ones, in any order. A missed one and an extra one both count against. The list holds names, or objects with `tool` or `name`, as `@blok/agent` answers in `calls`. |
| `"node": "workflows/ai/judge@1"` | What a node or workflow of yours says. |

A case that expects nothing at that place is not scored by that metric. `"expected": "team"` reads the expected value elsewhere, and `"min": 0.9` is
the least the metric may average.

### A judge

For a text with many right answers, ask another model. The judge is a workflow of yours. It gets `input`, `output`, `expected` and what `with` adds
as `${request.body.*}`, and answers `score` from 0 to 1 and, if it likes, `why`:

```json
{
  "metrics": {
    "helpful": {
      "node": "workflows/ai/judge@1",
      "with": { "about": "1: answers the question and is polite. 0.5: only one of the two. 0: none." }
    }
  }
}
```

Give it a clear scale and few steps, and read some of its answers before you trust it. Its calls count in the round's cost.

## Cases

| Key | |
|---|---|
| `cases` | `name`, `input` and `expected`. The input is the request body, or the whole request (`{ "body": .., "query": .. }`). |
| `csv` | A file beside this one with more cases: columns `name`, `input.text`, `expected.label`. A column such as `input.labels:json` holds JSON. |
| `auth` | Signs every case in as this subject. |
| `setup` | SQL run once on the round's database, as in `<workflow>.test.json`. |
| `stubs` | Made-up answers of nodes: `{ "slack/post-message@1": { "ts": "1" } }`. The node never runs. |
| `allow` | Nodes that may act outside for every case. |
| `connections`, `http` | Made-up connections and a pretend service, as in `<workflow>.test.json`. The round then never uses your own, costs nothing and asks nothing. |

**A round sends nothing.** It runs on a throwaway database, and a workflow that reaches a node which sends, charges or writes elsewhere is refused
until that node has a stub or is in `allow`. Asking a model is allowed, with the connections `blokctl dev` uses.

**From a run that went wrong.** With the app running, `blokctl eval ai/classify --add-run <run id>` adds the run as a case, with what it answered as
`expected`. Correct that, and take out what is personal. For a published app add `--app https://..` and a token in `BLOK_STUDIO_TOKEN`.

Fifty cases say more than five. A model does not answer twice the same, so do not trust a change of one case.

## What it costs

At a terminal, `blokctl eval` says what the round should cost, from the last one, and waits for your yes. Without a round to go by it asks for one
case first, then says what the others should cost. The prices are those of [`ai.prices`](ai-costs.md).

| Flag | |
|---|---|
| `--yes` | Does not ask. |
| `--max-cost 0.50` | Does not ask, and starts no more cases once that is spent. Cases already asked still end. Every model needs a price. |
| `--only refund` | Only the cases with this in their name. The round is not kept. |
| `--parallel 4` | Cases asked at once. Fewer when your provider limits you. |

## In a build

```bash
blokctl eval ai/classify --max-cost 0.50 --min 0.9 --max-drop 0.05 --json > round.json
```

It fails when a metric averages less than `--min` or fell more than `--max-drop` since the last round. A round that failed is not kept, and
neither is one in which a case got no answer, because the service stayed busy or a connection is missing. An error your workflow answers
with is an answer, and scores 0. `--against 2026-12-26T21-41-39Z` compares with another round, `--no-save` keeps none.
