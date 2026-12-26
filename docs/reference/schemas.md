# BLOK file schemas, v1

The files a BLOK app is written in have published JSON Schemas. Version 1 is frozen: this page
says what a release may change in them. For how BLOK versions its releases as a whole, see
[versioning](../releases/versioning.md).

| File | Schema (`$id`) | Reference |
| --- | --- | --- |
| `blok.json` | [`schemas/v1/blok.schema.json`](../../schemas/v1/blok.schema.json) | [blok-json.md](blok-json.md) |
| `workflows/v1/**/<name>.json` | [`schemas/v1/workflow.schema.json`](../../schemas/v1/workflow.schema.json) | [workflow.md](workflow.md) |
| `nodes/v1/**/<name>.contract.json` | [`schemas/v1/contract.schema.json`](../../schemas/v1/contract.schema.json) | [contract.md](contract.md) |
| `nodes/v1/**/<name>.test.json` | [`schemas/v1/node-test.schema.json`](../../schemas/v1/node-test.schema.json) | [node-test.md](node-test.md) |
| `dashboards/<name>.json` | [`schemas/v1/dashboard.schema.json`](../../schemas/v1/dashboard.schema.json) | [dashboard.md](dashboard.md) |
| `edge.json` (`blokctl edge --config`) | [`schemas/v1/edge.schema.json`](../../schemas/v1/edge.schema.json) | [edge.md](edge.md) |

Every schema's `$id` is
`https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/<name>.schema.json`, so an
editor can fetch it by that URL. The version is in the path: a v2 would live beside it in
`schemas/v2/`, and `schemas/v1/` would stay as it is.

## Using them

- `blokctl init` writes `"$schema"` with the `blok.json` URL, and `blokctl new node` writes it in
  the contract and in the starter `<name>.test.json`. Add it to older files by hand if you want
  your editor to check them; BLOK ignores the value.
- A workflow keeps `"$schema": "../../../.blok/project-workflow.schema.json"` (one more `../`
  when nested). `blokctl check` writes that file (so do `init`, `new` and the commands that add nodes): the v1 workflow schema with a
  step's `node` narrowed to this project's node and workflow ids. It names the v1 schema it was
  built from in its `$comment`.
- A dashboard keeps `"$schema": "../.blok/dashboard.schema.json"`, the v1 dashboard schema,
  which the same commands write beside it ([Studio dashboards](../guides/studio-dashboards.md)).
- The schemas are closed: a key they do not name is an error in the editor, so a misspelled
  `"inptus"` shows at once. In a workflow `blokctl check`, `dev` and `serve` refuse it too
  (`unknown_workflow_key`), with the name it was likely meant to have. A JSON Schema inside a BLOK file (a contract's `input` and `output`,
  a trigger's `body` and `query`, a step's `output`, a test's `generate`) stays open.

## What a release may change

The schemas follow the files BLOK reads, so they change only with them. Within v1:

- **A minor release (3.x.0)** may add: an optional field, an enum value, a description, and an
  optional `$defs` entry. A file valid against a schema stays valid against every later v1
  schema.
- **A patch release (3.x.y)** may only fix a description, or a schema that refused a file the
  loader accepts (the schema was wrong, never the file). Nothing structural changes otherwise.
- **Anything else is v2:** removing or renaming a field, making a field required, narrowing a
  type, a pattern or an enum, or giving a field a new meaning. A v2 ships as `schemas/v2/` next
  to v1, with a `### Upgrade` note in the CHANGELOG and a release that reads both.

A file written for a newer minor may use a field an older BLOK does not know; that BLOK's
schema flags it, and its loader may ignore or refuse it. `"blok"` in `blok.json` says which
release a project is on.

## How the schemas are kept

The schemas are built in Rust (`crates/blok-domain/src/schemas/`) from the same shapes the
loaders parse, and committed under `schemas/v1/`. The reference pages here, the field tables and
the [command reference](cli.md) (read from the CLI's own clap definitions) are generated, never
written by hand:

```bash
cargo run -p blok-cli --bin blokctl -- reference          # rewrite schemas/v1/ and docs/reference/*.md
cargo run -p blok-cli --bin blokctl -- reference --check  # fail when a committed file is stale
```

`cargo test -p blok-cli --test schemas_e2e` fails when a committed file differs from what the
code makes, so a schema change is always a reviewed edit of `schemas/v1/`: check it against the
rules above before you commit it. The same test checks that the schemas accept every contract,
test and workflow the official blocks and the standard library ship, and every file a blueprint
app scaffolds, and that they refuse a misspelled key.

This page is written by hand; every other page in this folder is generated.
