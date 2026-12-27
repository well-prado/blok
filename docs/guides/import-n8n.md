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
| Webhook, Chat, Telegram | An `http` trigger. The webhook keeps its path under `/webhook/`. |
| Form | A route under `/form/` with a [page of its own](forms.md): the same questions, choices and files. The form's last page (a text, a page of HTML, an address or a file) is the route's answer. |
| The next pages of a form | One run that waits between the pages. Each has the address `/form-waiting/<page>`, a random name made for that run, and its questions are worked out from the answers before. |
| WhatsApp Trigger, Slack Trigger | A route, `/whatsapp/<workflow>` or `/slack/<workflow>`, that checks the signature, answers at once and starts the workflow as a run of its own, for the same messages as in n8n. Give Meta or Slack that address; the app runs with `--workers`. A call with a bad signature gets a 401. |
| GitHub, Shopify, Calendly, ClickUp, Linear, Typeform, Stripe and HubSpot triggers | A route, `/<service>/<workflow>`, that checks the signature with the catalog's Node, answers at once and starts the workflow as a run of its own, for the same events as in n8n. n8n gave its address to the service by itself; here you do, once, and the report says where. |
| Jotform, Pipedrive, Postmark and Gumroad triggers | The same, but these sign nothing: the address keeps the part nobody can guess that it had in n8n. |
| Send and wait for a response, by Gmail, Outlook, SMTP, Telegram, Slack or WhatsApp | [`workflows/approvals/ask@1`](approvals.md), with the block and the channel's recipe added to the app. The run sleeps until the person approves, writes or fills the form, or the time ends. |
| Schedule, Cron, Interval | A `cron` trigger, in the workflow's time zone. |
| Error Trigger | A [`runs` trigger](failed-runs.md) for the workflows of the same import that named it for their errors, or for every one. |
| Gmail, IMAP, RSS, Drive, Sheets, Airtable, Notion, Google Calendar and Outlook triggers | A `stream` trigger fed by the catalog's `listen` Node. |
| Execute Workflow | A step that calls that workflow. When n8n did not wait for it, `run/start@1`. One written inside the step becomes a workflow of the import. |
| Edit Fields, IF, Filter, Switch, Merge, Sort, Limit, Split Out, Aggregate, Summarize, Remove Duplicates, Compare Datasets, Rename Keys, Compression (zip) | A handler each. |
| Remove Duplicates over its past runs | The same, with what it saw in the table `n8n_seen` of the project's database. |
| Edit Image: size, crop, format, information | The catalog's `image/*` Nodes. |
| Respond to Webhook with a file | The route's answer is the file, with its type. |
| Loop Over Items | An `each` over the batches, which runs the inside of the loop as a workflow of its own. |
| A loop drawn with arrows | An `each` with `until`, which takes one turn after the other, up to 1,000. |
| Data tables | Tables of the project's database, called `n8n_<name>`, made by two migrations: one for SQLite, one for Postgres. |
| Postgres | A query in `queries/<workflow>/`, run by `db/query@1` or `db/write@1` on the connection `postgres`. Values written into the SQL become parameters. |
| MySQL and SQL Server | The catalog's `mysql/query@1` and `mysql/execute@1`, or `sqlserver/query@1` and `sqlserver/execute@1`. |
| Wait | A short one holds the step; a long one is a `wait`, which survives a restart. |
| Wait for a call or for a form | The run sleeps until somebody calls the address the workflow gave out (`$execution.resumeUrl`, `/webhook-waiting/<page>`) or answers the form at `$execution.resumeFormUrl`. The first one counts; after the time limit the run goes on with the items it had. |
| Markdown, XML, HTML, dates and spreadsheets | A handler for the texts and dates; `xlsx/read@1`, `xlsx/write@1` and `csv/parse@1` for the files. |
| Code | A handler with the same JavaScript, marked for review. Of `this.helpers`, it has the files and `httpRequest`. |
| Code in Python | A Python handler with the same code. It reads items by the names of both of n8n's Pythons: `_items` and `_item`, or `_input`, `_json` and `_("Step")`. The packages it imports go to `requirements.txt`, for you to pin and install. |
| HTTP Request | [`http/request@1`](outside-services.md), with the files it downloads or sends. One signed in by OAuth takes a [connected account](connected-accounts.md). A key in the address goes in the connection, as `queryAuth`. |
| HTTP Request that follows the pages of the answer | A workflow that asks for one page after the other, until the one the step names as the last. With no limit in the step, it stops with an error after 1,000 pages. |
| An Agent with tools or a memory | A step that calls `workflows/agents/answer@1` of [`@blok/agent`](agents.md), with the block added to the app. Each tool is a workflow of its own, whose `input` says what the model fills (`$fromAI`): any service above, HTTP Request, a workflow, code, the calculator, Think, Wikipedia, another agent, or the tools of an MCP server. The conversation is kept in the project's database. |
| Vector stores: Supabase, Qdrant, Pinecone, Postgres (pgvector) and Simple Vector Store | Steps that cut the texts, make their vectors (OpenAI, Gemini, Mistral, Azure OpenAI or Ollama) and write or search the store. A store given to an agent, Answer questions with a vector store, and the Question and Answer Chain become the same steps, with the model's answer at the end. The Simple Vector Store, which n8n kept in its memory, is the table `n8n_vectors` of the project's database. |
| MCP Server Trigger | An [MCP server](mcp.md) of the app, in blok.json `mcp.servers`, at the address n8n used under `/mcp/`, with the same Bearer token or key. Each tool that hangs from it is a workflow with an `mcp` trigger. |
| Files on disk, and S3 | The catalog's `s3/*` Nodes, on the bucket of the connection `s3`: `blokctl objects serve` is [one of your own](objects.md). |
| Slack, Telegram, WhatsApp, Gmail, Google Sheets, Drive, Docs and Calendar, Notion, Airtable, HubSpot, GitHub, Supabase, Discord, X, LinkedIn, Todoist, Twilio, Redis, WordPress, YouTube, Reddit, Jira, ClickUp, monday.com, Trello, RSS, e-mail, Outlook, Teams, Excel, OneDrive, Microsoft To Do, Google Analytics, Contacts, Slides and Tasks, Shopify, WooCommerce, QuickBooks, MongoDB, Baserow, Nextcloud, Spotify, SSH, Hunter, Jina AI, Firecrawl, Salesforce, Pipedrive, Zendesk, Stripe, SendGrid, Mandrill, Brevo, NocoDB, Asana, Linear, GitLab, Mattermost, Dropbox, Box, Elasticsearch, MQTT, FTP (over SFTP), ElevenLabs, Google Translate, APITemplate.io, Hacker News | The catalog's Node, between a step that prepares its input and one that reads its answer. |
| OpenWeatherMap, Facebook Graph API, Perplexity, Apify | The same HTTP call, made by `http/request@1`, with the key in a connection. |
| Text Classifier, Sentiment Analysis | The connector's chat Node with a JSON schema; each item leaves by the branch of its answer. |
| Summarization Chain | One call with the whole text. |
| OpenAI's images and sound: generate or analyze an image, transcribe, make speech | The catalog's Node, with the file on the item. |
| Basic LLM Chain, Information Extractor, a plain Agent, OpenAI, Gemini, Anthropic, Ollama | The connector's chat Node, with a JSON schema when the answer has a shape, and the photos the question is about. An answer read as a list becomes an item for each line. |

These are always in **Missing**: the code of an agent's tool in Python, SQL put together while the workflow runs, other vector stores (MongoDB Atlas, Weaviate, Milvus) and
files on disk read by a pattern.

## Before you publish

1. Work through **Missing** in the report. `blokctl run <workflow id> --input '{..}'` stops at the first step that is not ready.
2. Create the connections it lists.
3. Read the **To review** steps, above all the code.
4. Send the same request to both and compare. When a workflow writes somewhere, point its connection at a test account first.
5. Change the address in the services that call your webhooks, then turn the n8n workflow off, so that nothing runs twice.

## Pitfalls

- **What was seen stays in n8n.** Remove Duplicates remembers from the first run here on, so that run takes everything as new.
- **HubSpot signs the address it calls.** Set `BLOK_PUBLIC_APP_URL` to the app's public address, or each of its calls gets 401.
- **A schedule with no time zone reads in UTC.** n8n used its server's time zone, which is not in the file. Set `timezone` in the `cron` trigger.
- **A failed call is tried again.** BLOK repeats an error that may pass, such as a 503, and the route answers 202 while it does. n8n failed at once. Put
  `"retries": 0` on the step to keep that. Steps whose error goes on to the next step already have it.
- **The rows of a data table stay in n8n.** The file has the table's columns, never its rows. Download them there as CSV and put them in `n8n_<name>`.
- **A database of the app's own needs no connection.** When the Postgres that n8n used becomes the app's, take `"connect": { "db": "postgres" }` out of
  the steps.
- **A count from Postgres is a number here**, where n8n gives `"3"`, a text.
- **Who may answer a question.** A question to a person takes only that person's answer. One to a Slack channel (by its id) or a Telegram group takes the
  answer of anybody in it. Waiting needs `blokctl serve --workers`, and the links need `BLOK_PUBLIC_APP_URL`.
- **A vector store must be there before.** n8n made the Qdrant collection or the Postgres table at the first text; make it once, with the size of the
  model's vectors. The texts n8n already put there are found as they are, by the same model.
- **The Simple Vector Store keeps its texts.** n8n lost them at each restart. A workflow that writes the same ones every day needs **Clear Store** on, or
  they are there twice. It reads every text of the store at each search: for more than a few thousand, use Postgres or Qdrant.
- **A run that waits needs three things.** `--workers`, `BLOK_PUBLIC_APP_URL` for the addresses it gives out, and the migration of the table `n8n_pages`,
  which the import writes. An address of n8n's own that somebody still holds does not work here.
- **A webhook whose run waits answers 202** with the `runId`, unless n8n answered before the wait. When the caller needs words of its own first, start the
  workflow from a small route with `run/start@1`.
- **An agent with tools answers later.** Each tool is a run of its own, so a route that waits for the agent answers 202 with the `runId`, and the app needs
  `--workers`. Answer the person from the workflow (a message on Telegram, an e-mail), or read the run. A conversation starts empty here.
- **An app's agents share one provider.** The report names an agent whose model was of another.
- **A long text is summarized in one call.** n8n cut it in pieces, summarized each and then the summaries. Today's models read the whole text; when yours does
  not, cut it with `text/chunk@1` and repeat the call with `each`.
- **An MCP client of the old address.** The first version of n8n's MCP Server Trigger spoke SSE at `/mcp/<path>/sse`. BLOK speaks Streamable HTTP, so
  give the clients `/mcp/<path>`. A wrong key gets 401 here, where n8n said 403.
- **Two questions at once in one conversation**: the second gets `busy`. n8n let them run together, each without the other's answer.
- **Fields lose their order between steps.** JSON has none, so a CSV made from data that came in a request has its columns in alphabetical order.
- **A spreadsheet of an unknown kind is read as `.xlsx`.** n8n's old Spreadsheet File found out the kind by itself. When yours is a CSV, call `csv/parse@1`
  instead. A file it wrote as an old `.xls` is an `.xlsx` here.
- **Dates before version 2 are in UTC**, as they were in n8n, whatever the workflow's time zone is.
- **A CSV read back is cleaner here.** n8n leaves an invisible mark in the name of the first column of the files it makes; BLOK does not.
