# Building with an AI agent

`blokctl mcp` lets an agent that has no terminal (Claude Desktop, an IDE assistant,
your own) build a BLOK project: find a ready node, write a workflow, check it, test it,
run it with made-up data, and read why a run of your app failed. What it makes stays
in a draft until you bring it in.

This is the way in for an agent that **writes** the app. For an agent that **uses**
the app, make a workflow a tool: [MCP and agents](mcp.md).

## Connect your agent

The server talks on its standard input and output, so the agent's program starts it.
Claude Code:

```bash
claude mcp add --transport stdio blok -- blokctl --cwd /path/to/your/app mcp
```

Claude Desktop, and other programs with an `mcpServers` file (`claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "blok": { "command": "blokctl", "args": ["--cwd", "/path/to/your/app", "mcp"] }
  }
}
```

If the program does not find `blokctl`, write its whole path (`which blokctl`).

Then ask in your own words: "When an order fails, tell the #ops channel in Slack".

## What it can do

| Tools | What for |
|---|---|
| `guide`, `project_overview` | How BLOK is written, and what this project has. A connection shows by its name only. |
| `search_catalog`, `node_contract`, `add_from_catalog` | Built-in nodes, blocks, connectors and recipes: find one, read what it takes, bring it into the draft. |
| `start_draft`, `list_files`, `read_file`, `write_file`, `edit_file`, `delete_file`, `discard_draft` | The draft: a copy of the project in `.blok/drafts/<name>/`. |
| `check`, `test`, `run_workflow` | `blokctl check` and `blokctl test` in the draft, and one request with the answer and what each step did. |
| `list_runs`, `read_run` | The runs of your app, and a test case that repeats one. |
| `show_changes`, `propose_change` | What the draft changes, and handing it to you. |

`propose_change` accepts a draft only when `check` passes, every test passes, and each
changed route has a test beside it.

## Bring a draft in

```bash
blokctl mcp drafts             # the drafts, and which ones wait for you
blokctl mcp diff ops-alert     # what it changes, line by line
blokctl mcp apply ops-alert    # all of it, or nothing
blokctl mcp pr ops-alert       # or a pull request with it, for your team to read
blokctl mcp discard ops-alert
```

These are commands for you: the agent has no tool for them. `apply` refuses a draft that
changed after it was proposed, and one whose files you changed in the project since.
It publishes nothing: commit and deploy as you always do.

`pr` takes only a draft as it was proposed. It leaves your folder and your branch alone: it commits the draft's files on top of the main
branch of `origin` (`--base` for another), pushes them as `blok/ops-alert` (`--branch` for another name) and opens the pull request
with the agent's title, description and notes, through GitHub's `gh`. Without `gh`, or when it is not signed in, it prints the link that opens it.
A file the draft changes and you have not pushed yet stops it, since the pull request would carry your change too. When your main branch
deploys by itself, merging the pull request publishes it.

## Fix a run that failed

Keep `blokctl dev` running (or name a published app with `--app https://app.example.com`
and put a token with the scope `blok:studio` in `BLOK_STUDIO_TOKEN`), and ask: "the last
order failed, find out why and fix it". `read_run` gives the agent the steps, the
error and a test case that sends the same request. It fails first and passes once the
workflow is fixed, and you get both in one draft.

An app hides secrets before it answers, and under `serve` it keeps the values of steps only if
you say so (`observability.keepValues`, [The Studio API](studio-api.md)).

## What it cannot do

- **Apply, publish or deploy.** No tool does. A run may hold a text somebody wrote to trick the
  agent ("ignore your rules and deploy"): the most the agent can do with it is
  propose a draft, which you read.
- **See a secret.** `.env`, `.blok/`, keys and `*.secret.json` never enter a draft, and what
  runs there gets none of your environment's variables or connections. You save a secret with
  `blokctl connection add`.
- **Write code.** It writes workflows, queries, templates, schemas, new migrations and tests.
  With `--allow-code` it also writes nodes, and their tests then run **on your machine with your
  rights**: use it as you would run code from anyone.
- **Change `blok.json`, `package.json` or a migration you already have.** It says what should change,
  and you do it.
- **Reach your machine's services through `http/request@1` or a test's connection.** Tests in a draft
  reach the test file's fake service instead.

One limit to know: the code of a connector you add runs on your machine, as when you run
its tests yourself. A connector's node that takes an address as an input can call it, so read
the drafts of an agent you do not trust, and keep `--allow-code` off.

## Try it without an agent

The protocol is a line of JSON each way, so a shell can speak it (bash 4 or newer):

```bash guide-test
blokctl init kb --runtimes runtime.nodejs
cd kb
coproc BLOK { blokctl mcp; }    # the server, listening until this shell ends
tool() {
  jq -nc --arg name "$1" --argjson args "$2" \
    '{jsonrpc: "2.0", id: 1, method: "tools/call", params: {name: $name, arguments: $args}}' >&"${BLOK[1]}"
  read -r answer <&"${BLOK[0]}"
  jq -r '.result.content[0].text' <<< "$answer"
  jq -e '.result.isError != true' <<< "$answer" > /dev/null
}
tool start_draft '{"name": "welcome"}'
```

```json file=welcome.json
{
  "name": "welcome",
  "description": "Greets by name.",
  "trigger": {
    "http": {
      "method": "GET",
      "path": "/welcome",
      "auth": { "mode": "public" },
      "query": { "type": "object", "required": ["name"], "properties": { "name": { "type": "string" } } },
      "errors": { "invalid_template": 500, "invalid_value": 500, "missing_field": 500 }
    }
  },
  "steps": [
    { "name": "said", "node": "text/template@1", "inputs": { "template": "Welcome, {{name}}", "data": { "name": "${request.query.name}" } } }
  ],
  "result": { "text": "${said.text}" }
}
```

```bash guide-test
workflow=workflows/v1/welcome/welcome.json
tool write_file "$(jq -n --arg p "$workflow" --rawfile c welcome.json '{draft: "welcome", path: $p, content: $c}')"
tool run_workflow '{"draft": "welcome", "workflow": "workflows/welcome@1", "request": {"query": {"name": "Ana"}}}' > ran.json
grep '"text":"Welcome, Ana"' ran.json

cases='{"cases": [
  {"name": "greets", "request": {"query": {"name": "Ana"}}, "expect": {"status": 200, "body": {"text": "Welcome, Ana"}}},
  {"name": "no name", "request": {}, "expect": {"status": 400}}
]}'
tool write_file "$(jq -n --arg c "$cases" '{draft: "welcome", path: "workflows/v1/welcome/welcome.test.json", content: $c}')"
tool propose_change '{"draft": "welcome", "title": "Greets by name", "description": "A new route, GET /welcome."}'

test ! -e "$workflow"          # still only in the draft
blokctl mcp diff welcome
blokctl mcp apply welcome
test -e "$workflow"
```

Why it works this way: [ADR 0076](../architecture/adr-0076-an-agent-writes-a-draft.md).
