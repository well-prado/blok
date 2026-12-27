# Getting started

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh   # macOS, Linux
brew install well-prado/tap/blokctl                                                 # or Homebrew
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/well-prado/blok/main/install.ps1 | iex
```

Each checks the SHA-256 of what it downloads from the [releases](https://github.com/well-prado/blok/releases). `blokctl` needs nothing else; each language
you write handlers in needs its toolchain (`node`, `bun`, `python3`, `go`, ...).
`blokctl runtime list` shows which are ready.

## Create an app

```bash guide-test
blokctl init my-app --runtimes runtime.nodejs
cd my-app
```

```bash guide-server
blokctl dev
```

`blokctl dev` serves the app on http://127.0.0.1:3000 and reloads it when a file changes. It keeps the data in `.blok/dev.sqlite`, and also
serves Studio, which shows every run (`blokctl studio` starts the app and opens it in the browser), OpenAPI at `/openapi.json` and, once a
workflow is a tool, MCP at `/mcp`. Leave it running and open another terminal in `my-app`. The starter has one route:

```bash guide-test
curl -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "world"}'
```

It answers `{"greeting":"Hello, world!"}`.

When you want a whole system instead (sign-in, CRUD resources, a page app, deploy files), start from a blueprint: `blokctl blueprints list`,
then `blokctl new shop --blueprint saas`.

## Your first node

A node is one operation. Create one:

```bash guide-test
blokctl new node math/add@1 --runtime nodejs
```

It writes three files in `nodes/v1/add/`, with a starter that echoes its input. Make them add two numbers. The **contract** says what goes in,
what comes out, and why no ready-made node would do:

```json file=nodes/v1/add/add.contract.json
{
  "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/contract.schema.json",
  "id": "math/add@1",
  "description": "Adds two numbers.",
  "input": {
    "type": "object",
    "properties": { "a": { "type": "number" }, "b": { "type": "number" } },
    "required": ["a", "b"],
    "additionalProperties": false
  },
  "output": {
    "type": "object",
    "properties": { "sum": { "type": "number" } },
    "required": ["sum"],
    "additionalProperties": false
  },
  "errors": [],
  "effects": [],
  "reuse": { "checked": ["money/sum@1"], "why": "The first node of the tutorial; money/sum@1 adds only whole cents." }
}
```

The **handler** does the work:

```js file=nodes/v1/add/add.mjs
export default async function execute(input) {
  return { sum: input.a + input.b };
}
```

And the **test** says what must hold:

```json file=nodes/v1/add/add.test.json
{
  "node": "math/add@1",
  "cases": [
    { "name": "adds", "input": { "a": 2, "b": 3 }, "expect": { "output": { "sum": 5 } } },
    { "name": "a text is refused", "input": { "a": "two", "b": 3 }, "expect": { "error": "invalid_input" } }
  ]
}
```

```bash guide-test
blokctl test math/add@1
```

## Your first route

A workflow says when nodes run. This one runs yours on `POST /add`:

```bash guide-test
blokctl new workflow add --node math/add@1 --method POST --path /add
```

`workflows/v1/add/add.json` comes wired from the node's contract: the fields the request must have, and `${request.body.a}` for the node's `a`.
A later step would read the sum as `${add.sum}`. Call it, then check the whole project:

```bash guide-test
sleep 1   # dev reloads the new files
curl -sf -X POST http://127.0.0.1:3000/add -H 'content-type: application/json' -d '{"a": 2, "b": 3}'   # {"sum":5}

blokctl check                # every field a workflow reads exists
blokctl doctor --workflows   # names, descriptions and bodies
blokctl doctor --reuse       # nothing here copies what BLOK already has
```

The same workflow can be written in TypeScript or Rust: see
[the README](../README.md#the-same-workflow-as-code).

## Reuse before you write

Most steps need no code of yours. Look first for a built-in node (`db/query@1`, `db/write@1`, `http/request@1`, `queue/enqueue@1`,
`render/template@1`, `data/map@1` and the standard library), a block (`blokctl blocks list`), or one of the catalog's nodes and connectors.
This one finds a place by its name, and needs no account:

```bash
blokctl node search place
blokctl node add open-meteo/search-place@1
blokctl new workflow places/find --node open-meteo/search-place@1 --method GET
curl 'http://127.0.0.1:3000/places/find?name=Lisbon&limit=1'
```

## Next

- [The project database](guides/database.md): your first table, read and written with plain SQL.
- [Queues and crons](guides/queues.md): work that goes on after the answer.
- [Working on a workflow in Studio](guides/studio-workflows.md): the same workflow, in the browser.
- [Concepts](concepts.md): what a contract, an effect and a durable run are.
- [All guides](guides/README.md): auth, webhooks, deploy, observability and more.
- [CLI reference](reference/cli.md).
- [Deploy](guides/deploy.md): `blokctl cloud deploy`, or `blokctl deploy init` for your
  own platform.
