# Ready parts: blocks, connectors, recipes and blueprints

Most steps of an app exist already. Look before you write, from the nearest shelf to the farthest:

| Shelf | What it has | Find it | Add it |
|---|---|---|---|
| Built-in nodes | The database, HTTP, queues, templates, money, tokens, CSV, Excel, QR codes | `blokctl doctor --reuse` lists them | Nothing to add: write its id in a step |
| Blocks | Sign-in, billing, teams, mail, storage, approvals, an AI agent: nodes, workflows and tables | `blokctl blocks list` | `blokctl add block @blok/auth --db sql` |
| Connectors | One outside service: Slack, Stripe, OpenAI, Postgres, Google Sheets, and hundreds more | `blokctl catalog search slack` | `blokctl add connector slack` |
| Single nodes | One node of the catalog, without the rest | `blokctl node search send email` | `blokctl node add <family/name@1>` |
| Recipes | A whole feature, with what it needs: a contact form, recurring billing | `blokctl catalog search <words>` | `blokctl add recipe contact-form` |
| Blueprints | A whole app to start from | `blokctl blueprints list` | `blokctl new shop --blueprint saas` |

Built-in nodes, blocks and blueprints are inside `blokctl`. Connectors, single nodes and recipes come from the
[BLOK catalog](https://github.com/well-prado/blok-catalog), read with `git` when you ask for one.

## What "add" does

It copies the source into your project. There is no package to update behind your back, and nothing hidden:

```bash guide-test
blokctl init desk --runtimes runtime.nodejs
cd desk
blokctl blocks list
blokctl add block @blok/teams --db sql
ls nodes/v1 workflows/v1 migrations
blokctl check
blokctl test
```

- **Nodes** go to `nodes/`, **workflows** to `workflows/`, **tables** to `migrations/`, each with its tests.
- `blok.lock` records the version and a checksum of what came from the catalog. Commit it.
- The files are yours: change them. An upgrade keeps your changes.

A connector asks for its account. The command that adds it prints the line to run, for example:

```bash
blokctl add connector slack
blokctl connection add slack --name slack --field botToken=xoxb-...
```

Then use it as any node, and say which connection it gets:

```json
{ "name": "told", "node": "slack/send-message@1", "connect": { "slack": "slack" },
  "inputs": { "channel": "#orders", "text": "Order ${request.body.id} came in." } }
```

[Connections](connections.md) says how the account is kept in production, and
[connected accounts](connected-accounts.md) how to use the ones a person signs in to, such as Gmail.

## See what you wrote that already exists

```bash guide-test
blokctl doctor --reuse
```

It lists each node of yours that a built-in one, a block or a catalog node covers, and the share of steps that run on ready
nodes. A node you still need says why in its contract, `"reuse": { "checked": [..], "why": ".." }`. In CI, `--min 80` fails
below 80%.

## Upgrade

```bash
blokctl upgrade --check     # what would change, and the notes of each release; writes nothing
blokctl upgrade
```

It takes the newest `blokctl`, then brings the blocks and connectors of the project, the deploy files and the `@blokjs/*`
packages to its versions. Where you changed a file, both changes are merged. Where both changed the same lines, the command
lists `CONFLICT <path>` and exits with an error, and you choose. A file you deleted stays deleted.

Read the notes: they say what a release asks of you. Then run `blokctl check` and `blokctl test`, and commit. To upgrade one
thing only, `blokctl upgrade block <name>` or `blokctl upgrade connector <name>`.

### Security fixes

`blokctl doctor` warns when an official block (`@blok/*`) of the project lacks a security fix:

```text
Warning: @blok/auth 3.7.0 lacks 1 security fix(es):
  - fixed in 3.7.1: Access from before a person proved their e-mail could outlive it (BLOK-755)
  Run `blokctl upgrade`, then deploy.
```

- **You changed files of that block:** `doctor` names them and says that it cannot be sure, since a fix you made by hand does not
  show in the block's version.
- **An upgrade left a conflict:** `doctor` names each file until you resolve its `<<<<<<<` markers, or merge its new version from
  `.blok/upgrade/` and delete that copy. Until then a fix may be missing, though the block has the new version.
- **It is a warning:** `doctor` does not fail because of it.
- **It asks no server.** It knows the fixes released up to the version of the `blokctl` you run, so an old `blokctl` says nothing
  about a newer fix. `blokctl upgrade --check` looks for a newer release.

[Versioning](../releases/versioning.md) says what may change between releases, and for how long each is supported.

## Share a node

```bash
blokctl node publish orders/label@1 --to ../blok-catalog
```

This checks the node (closed contract, tests, no secrets from the environment, no imports from outside its folder) and writes
it into your copy of the catalog, ready for a pull request. `--from <folder or git URL>`, or `BLOK_CATALOG`, makes every
command here read another catalog, such as a private one of your company.

## Learn more

- [Writing a workflow](workflows.md) and [testing](testing.md).
- [Moving from n8n](import-n8n.md): your workflows become BLOK workflows on catalog nodes.
- [Several runtimes](languages.md), for nodes in another language.
