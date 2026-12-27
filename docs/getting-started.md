# Getting started

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh   # macOS, Linux
brew install well-prado/tap/blokctl                                                 # or Homebrew
```

On Windows, download `blokctl-x86_64-pc-windows-msvc.exe` from the
[releases](https://github.com/well-prado/blok/releases). `blokctl` needs nothing else; each language
you write handlers in needs its toolchain (`node`, `bun`, `python3`, `go`, ...).
`blokctl runtime list` shows which are ready.

## Create an app

Start from a blueprint when you want a whole system (sign-in, CRUD resources, a page app, deploy
files), or from the starter:

```bash
blokctl blueprints list
blokctl new shop --blueprint saas        # a whole system
# or
blokctl init my-app --runtimes runtime.nodejs
cd my-app
blokctl dev
```

`blokctl dev` serves the app on http://127.0.0.1:3000 with Studio (`blokctl studio` opens it in the browser), OpenAPI at
`/openapi.json` and, once a workflow is a tool, MCP at `/mcp`, on a SQLite database in `.blok/dev.sqlite`, and reloads when
`nodes/` or `workflows/` change. The starter has one route:

```bash
curl -X POST localhost:3000/hello -H 'content-type: application/json' -d '{"name": "world"}'
```

## Reuse before you write

Before writing a node, look for one: a built-in node (`db/query@1`, `db/write@1`,
`http/request@1`, `queue/enqueue@1`, `render/template@1`, `data/map@1` and the standard library),
a block (`blokctl blocks list`; `blokctl add block @blok/auth --db sql`), a connector
(`blokctl catalog search slack`) or a catalog node (`blokctl node search <words>`).
`blokctl doctor --reuse` flags a node of yours that duplicates one of them.

## Your first node

```bash
blokctl new node math/add@1 --runtime nodejs
```

This writes `nodes/v1/add/`: the contract (`add.contract.json`, a closed JSON Schema for input and
output, its errors and effects), the handler (`add.mjs`) and its test (`add.test.json`):

```js
export default async function execute(input) {
  return { sum: input.a + input.b };
}
```

```bash
blokctl test math/add@1
```

## Your first route

```bash
blokctl new workflow add --node math/add@1 --method POST --path /add
```

`workflows/v1/add/add.json` wires the route to the node; `${request.body.a}` reads the request and
`${add.sum}` a step's output. Check everything statically, then call it:

```bash
blokctl check && blokctl doctor && blokctl doctor --reuse
curl -X POST localhost:3000/add -H 'content-type: application/json' -d '{"a": 2, "b": 3}'
```

## Next

- [Concepts](concepts.md): what a contract, an effect and a durable run are.
- [Guides](guides/README.md): auth, the database, queues, webhooks, deploy, observability.
- [CLI reference](reference/cli.md).
- [Deploy](guides/deploy.md): `blokctl cloud deploy`, or `blokctl deploy init` for your
  own platform.
