# Bringing workflows from n8n

`blokctl import n8n` reads the file n8n gives when you download a workflow and writes a BLOK workflow that does the same: the triggers, the steps, the
expressions and the calls. What it cannot translate stays in place as a step that stops the run and says what is missing. Nothing disappears.

In n8n, open the workflow's menu and choose **Download**. The file never has your credentials in it.

## Import one

Start from an empty folder:

```bash guide-test
blokctl init . >/dev/null
```

This is a small export: it takes an order, keeps the lines in stock, works out each total and answers with the list.

```json file=exports/order-lines.json
{
  "name": "Order lines",
  "nodes": [
    { "id": "1", "name": "Webhook", "type": "n8n-nodes-base.webhook", "typeVersion": 2, "position": [0, 0],
      "parameters": { "httpMethod": "POST", "path": "order-lines", "responseMode": "lastNode", "options": {} } },
    { "id": "2", "name": "Split the lines", "type": "n8n-nodes-base.splitOut", "typeVersion": 1, "position": [200, 0],
      "parameters": { "fieldToSplitOut": "body.lines", "options": {} } },
    { "id": "3", "name": "In stock", "type": "n8n-nodes-base.filter", "typeVersion": 2.2, "position": [400, 0],
      "parameters": { "conditions": { "combinator": "and", "conditions": [
        { "leftValue": "={{ $json.stock }}", "rightValue": 0, "operator": { "type": "number", "operation": "gt" } } ] }, "options": {} } },
    { "id": "4", "name": "Total", "type": "n8n-nodes-base.set", "typeVersion": 3.4, "position": [600, 0],
      "parameters": { "assignments": { "assignments": [
        { "name": "sku", "type": "string", "value": "={{ $json.sku }}" },
        { "name": "total", "type": "number", "value": "={{ ($json.price * $json.quantity).round(2) }}" } ] }, "options": {} } },
    { "id": "5", "name": "One list", "type": "n8n-nodes-base.aggregate", "typeVersion": 1, "position": [800, 0],
      "parameters": { "aggregate": "aggregateAllItemData", "destinationFieldName": "lines", "options": {} } }
  ],
  "connections": {
    "Webhook": { "main": [[{ "node": "Split the lines", "type": "main", "index": 0 }]] },
    "Split the lines": { "main": [[{ "node": "In stock", "type": "main", "index": 0 }]] },
    "In stock": { "main": [[{ "node": "Total", "type": "main", "index": 0 }]] },
    "Total": { "main": [[{ "node": "One list", "type": "main", "index": 0 }]] }
  },
  "settings": {}
}
```

```bash guide-test
blokctl import n8n exports/order-lines.json
blokctl check
```

You can name several files, or a folder. Give workflows that call each other to the same import, so that the calls find each other.

Now ask it:

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
APP=$!
trap 'kill $APP' EXIT
curl -s --retry 30 --retry-connrefused --retry-delay 1 -o /dev/null http://localhost:3000/health
curl -s -X POST http://localhost:3000/webhook/order-lines -H 'content-type: application/json' \
  -d '{"lines":[{"sku":"A","price":10.5,"quantity":3,"stock":2},{"sku":"B","price":1,"quantity":1,"stock":0}]}' | tee answer.json
grep -q '"total":31.5' answer.json && ! grep -q '"sku":"B"' answer.json
```

## What it writes

| Where | What |
|---|---|
| `workflows/v1/<workflow>/` | One BLOK workflow for each trigger, and one for the inside of each loop. |
| `nodes/v1/<workflow>/` | A small handler for each step that worked on items: Edit Fields, IF, Merge, Code. |
| `nodes/v1/<connector>/` | The ready Nodes of the catalog that the services became. |
| `nodes/v1/n8n/` | What those handlers share: lists of items, n8n's own text, number and date functions, dates in the workflow's time zone. |
| `import-n8n/<workflow>.md` | The report. |

All of it is yours to change. `--force` imports a file again, over your changes.

## The report

The first line says how much was translated: `92% translated: 23 of 25 nodes, 4 to review`. Then:

- **Missing**: steps that stop the run with `not_translated`, and why. Each handler has a line `pending: "..."`: write the step, then take that line out.
- **To review**: steps that run, with a difference or something for a person to read. Code nodes are always here.
- **Connections to create**: one `blokctl connection add` for each credential the workflow used.

`--json` prints the same report for a script.

## What becomes what

| In n8n | Here |
|---|---|
| Webhook, Form, Chat, Telegram | An `http` trigger. The webhook keeps its path under `/webhook/`. |
| Schedule, Cron, Interval | A `cron` trigger, in the workflow's time zone. |
| Error Trigger | A [`runs` trigger](failed-runs.md) for the workflows of the same import that named it for their errors, or for every one. |
| Gmail, IMAP, RSS, Drive, Sheets, Airtable, Notion triggers | A `stream` trigger fed by the catalog's `listen` Node. |
| Execute Workflow | A step that calls that workflow. When n8n did not wait for it, `run/start@1`. |
| Edit Fields, IF, Filter, Switch, Merge, Sort, Limit, Split Out, Aggregate, Summarize, Remove Duplicates | A handler each. |
| Loop Over Items | An `each` over the batches, which runs the inside of the loop as a workflow of its own. |
| Wait | A short one holds the step; a long one is a `wait`, which survives a restart. |
| Code | A handler with the same JavaScript, marked for review. |
| HTTP Request | [`http/request@1`](outside-services.md), with the files it downloads or sends. A key in the address goes in the connection, as `queryAuth`. |
| Slack, Telegram, WhatsApp, Gmail, Google Sheets, Drive, Docs and Calendar, Notion, Airtable, HubSpot, GitHub, Supabase, Discord, X, LinkedIn, Todoist, Twilio, Redis, WordPress, RSS, e-mail | The catalog's Node, between a step that prepares its input and one that reads its answer. |
| Basic LLM Chain, Information Extractor, a plain Agent, OpenAI, Gemini, Anthropic | The connector's chat Node, with a JSON schema when the answer has a shape. |

These are always in **Missing**: loops drawn with arrows, agents with tools or memory, Python code, data tables,
SQL databases, multi-page forms, and "send and wait for an answer", for which [`@blok/approvals`](approvals.md) is the ready block.

## Before you publish

1. Work through **Missing** in the report. `blokctl run <workflow id> --input '{..}'` stops at the first step that is not ready.
2. Create the connections it lists.
3. Read the **To review** steps, above all the code.
4. Send the same request to both and compare. When a workflow writes somewhere, point its connection at a test account first.
5. Change the address in the services that call your webhooks, then turn the n8n workflow off, so that nothing runs twice.

## Pitfalls

- **A schedule with no time zone reads in UTC.** n8n used its server's time zone, which is not in the file. Set `timezone` in the `cron` trigger.
- **A failed call is tried again.** BLOK repeats an error that may pass, such as a 503, and the route answers 202 while it does. n8n failed at once. Put
  `"retries": 0` on the step to keep that. Steps whose error goes on to the next step already have it.
- **A failed item stops the step.** When a step calls a service for ten items and the third fails, the others are not tried, even if the error goes on.
- **Fields lose their order between steps.** JSON has none, so a CSV made from data that came in a request has its columns in alphabetical order.
- **A CSV read back is cleaner here.** n8n leaves an invisible mark in the name of the first column of the files it makes; BLOK does not.
