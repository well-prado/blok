# The Studio API

`/__blok/api/v1` is what the Studio reads, and a script of yours can read it too (ADR 0073). It is the same API in `blokctl dev`, on a server
and in BLOK Cloud. This guide asks it about one run: an order that waits for an approval.

```bash guide-test
blokctl init orders --runtimes runtime.nodejs
cd orders
mkdir -p workflows/v1/orders/approve
```

```json file=workflows/v1/orders/approve/approve.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/approve",
  "description": "Gives an order a number, waits for a person and answers what they said.",
  "trigger": { "http": { "method": "POST", "path": "/orders", "auth": { "mode": "public" }, "errors": { "random_unavailable": 503 } } },
  "steps": [
    { "name": "number", "node": "id/uuid@1" },
    { "name": "approval", "wait": { "event": "approval", "timeout": "2d" } },
    {
      "name": "thanks",
      "if": "${approval.payload.ok} == true",
      "node": "data/map@1",
      "inputs": { "data": "Order ${number.id} approved" }
    }
  ],
  "result": { "order": "${number.id}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
api=http://127.0.0.1:3000/__blok/api

curl -s "$api/v1"      # the version, what you may do here, what this app keeps
run=$(curl -s -X POST http://127.0.0.1:3000/orders | grep -o '"runId":"[^"]*"' | cut -d'"' -f4)
curl -s "$api/v1/runs/$run" > waiting.json
cat waiting.json
grep -q '"status":"waiting"' waiting.json

# Follow it as it happens, from another terminal: the stream ends with the run.
curl -sN "$api/v1/live?run=$run" > live.txt &
follow=$!
sleep 2

# Approve it. The run goes on by itself, and the wait's output is what the signal carried.
curl -s -X POST "$api/runs/$run/signals/approval" -H 'content-type: application/json' -d '{"ok": true}'
curl -s -X POST "$api/runs/$run/resume" > /dev/null
curl -s "$api/v1/runs/$run" > done.json
grep -q '"status":"completed"' done.json
grep -q '"payload":{"ok":true}' done.json
grep -q '"input":{"kept":true,"value":{"data":"Order ' done.json   # what the last step was given

wait $follow
grep -q '^data: .*"path":"thanks",.*"state":"succeeded"' live.txt

# The workflow, to draw it: each block says its lines in the file.
curl -s "$api/v1/workflows/workflows/orders/approve@1" > workflow.json
grep -q '"file":"workflows/v1/orders/approve/approve.json"' workflow.json
grep -q '"lines":{"first":7,"last":7}' workflow.json
curl -s "$api/v1/map"      # every workflow, and which one hands work to which

# The nodes a workflow can use, by word.
curl -s "$api/v1/nodes?q=unique+id" > nodes.json
grep -q '"id":"id/uuid@1"' nodes.json
kill %1
```

## What a run answers

| Field | What it is |
|---|---|
| `run` | Its id, workflow, `status`, times, `error`, `message` (the text of the error alone), `attempt`, `retryAtMs` when it will try again, `waitingUntilMs`, `input` and `output`. |
| `workflow` | The workflow it executed, to draw it. |
| `workflowFrom` | `run`: the plan the run started with. `now`: no plan was kept, so this is the workflow loaded now. |
| `workflowIsCurrent` | Whether a new run would take the same workflow. `null` when the run kept no plan. |
| `steps` | Every step in the workflow's order, and the steps of undos after them. |
| `moreSteps` | `true` when the run has more than the 2,000 steps answered. |

`status` is `running`, `waiting`, `retrying` (a passing error, and another try is due), `queued`, `unwinding`, `stuck`, `completed`, `failed`,
`compensated`, `cancelled` or `abandoned`. A waiting run is not a failed one, and neither is a cancelled one: `cancel` says who stopped it and why.

| Of a step | What it is |
|---|---|
| `path` | Its key in the run, the same on every retry: `charge`, `pay:charge` inside a called workflow, `fan[1]` of an `each`, `c3:yes` inside the fourth entry. |
| `kind` | `step`, `wait` or `undo`. |
| `at` | Its place in the workflow's own definition (`/steps/3/conditions/1/steps/0`), as `at` of a block in `/workflows/:id`. Two branches may hold steps of one `path`: only the one that ran is not `not_run`. The steps of an undo have none, and a called workflow's are places in that workflow. |
| `state` | `succeeded`, `failed`, `running`, `waiting`, `interrupted` (it started and the run ended with no word of it) or `not_run`. |
| `startedAtMs`, `durationMs`, `attempts`, `error` | When it first started, how long it took, how often it started and its error code. A wait has no duration until it ends. |
| `caught` | Its `catch` took the error and the run went on. |
| `undo` | `running`, `done` or `failed`, once its undo started. |
| `event`, `untilMs` | What a wait waits for, and when it is due. |
| `childRunId` | The run a `run/start@1` step started. |
| `input`, `output`, `message` | What it was given, what it returned and the text of its error. |

The runs themselves are listed by `GET /__blok/api/v1/runs`, found by state, time, person or tag: see [Finding a run](finding-runs.md).

## What the app keeps

A value is `{ "kept": true, "value": .. }`, or `{ "kept": false }` when the app stored none. A durable run always has its steps' outputs. The rest is
yours to choose in blok.json:

```json
{ "observability": { "keepValues": "failures" } }
```

| `keepValues` | Which runs keep the input, output and error text of their steps |
|---|---|
| `all` | Every run in the history. What `blokctl dev` does when you say nothing. |
| `failures` | The ones that failed. |
| `none` | None. What `blokctl serve` does when you say nothing. |

`BLOK_KEEP_VALUES` wins over blok.json. The values go away with the run's trace (`retention.traces`), and a value over 64 KiB is left out, with
`"why": "too_large"`. Think before you keep them in production: they are your customers' data.

Secrets are hidden as everywhere (`"redact"` in blok.json), before they are written: a password, a session cookie or a `neverStore` header stays hidden also when a later step takes it under another name. Under `blokctl serve` the API asks for a token with the `blok:studio`
scope, like all of `/__blok`.

## A workflow, to draw it

`GET /__blok/api/v1/workflows` lists them, and `/workflows/<id>` answers one (its slashes stay as they are):

| Field | What it is |
|---|---|
| `workflow` | Its id, name, `triggers`, `shape`, and its `file`, `language` (`json`, `rust`, `typescript`), `hash` and `editable`: Studio writes JSON files only. |
| `definition` | The workflow as BLOK loaded it. |
| `entries` | Its blocks, one inside the other. |
| `links` | What ties it to the other workflows, as in the map below. |

`shape` is the blocks in order, one letter each, for a small drawing in a list: `b` a step, `s` a step with `each`, `w` a wait, `t` a transaction,
`p` a parallel, `f` a `fail`, and `d` a decision, followed by its first branch.

A block has:

| Field | What it is |
|---|---|
| `at` | Its JSON pointer in `definition`, and its name on the canvas: two branches may hold steps of one name. |
| `kind` | `step`, `wait`, `fail`, `conditions`, `parallel` or `transaction`. |
| `path` | The path the same step has in a run, so a run is drawn on the same blocks. An `each` step adds `[0]`, `[1]`, ... |
| `lines` | `first` and `last` line in `file`, in JSON, Rust and TypeScript alike. |
| `calls` | The workflow the step calls. |
| `fromAccessRule` | BLOK put it there for the trigger's `access` rule. It is in no file. |
| `branches`, `entries`, `onError`, `undo` | The blocks inside it. |

## Which workflow hands work to which

`GET /__blok/api/v1/map` answers every workflow and the `links` between them: `kind`, `from`, `at` (the step), `through` (the queue, stream or
channel) and `to`.

| `kind` | What ties them |
|---|---|
| `call` | A step whose node is the other workflow. |
| `start` | `run/start@1`. |
| `queue` | `queue/enqueue@1` and the other's `queue` trigger. |
| `stream` | `stream/append@1` or `stream/append-batch@1` and the other's `stream` trigger. |
| `channel` | `realtime/publish@1` and the other's `channel` trigger, or a `live` route. `run:${order.id}` reaches a route on `run:${request.params.id}`. |
| `lines`, `frames`, `refused` | What an `http` trigger hands to its `run`. |
| `runs` | The other's `runs` trigger is told when a run of this one goes wrong. |

`"to": null` means that no workflow here takes it: an outside worker does, or the name is misspelled. With `"why": "dynamic"` the name is only known
when the step runs. The links come from the workflows as written: a job that a node's own code queues is not among them.

## A run as it happens

`GET /__blok/api/v1/live?run=<id>` follows one run and `?workflow=<id>` every run of a workflow, as server-sent events. Nothing is asked again each
second: the steps say when they start and end.

| Event | What it carries |
|---|---|
| `run` | The run whole, as `/runs/<id>` answers it. Draw this instead of what you had. |
| `step` | `runId`, `workflow`, `path`, `node`, `state` (`running`, `succeeded`, `failed`), `atMs`, `durationMs` and the error's code. |
| `state` | The same for the run itself, which may also be `waiting`. |
| `end` | The run is over and so is the stream: close it, or the browser opens it again. |
| `open` | A workflow is followed from here on. |
| `reset` | News were lost: read the workflow's runs again. |
| `unknown` | This app keeps no such run yet. The stream stays open: a plain run is kept once it ends. |

- **No value travels as news.** Inputs and outputs come with `run`, with their secrets hidden.
- **A connection that drops goes on where it was.** Each event has an `id`; the browser sends the last one back by itself as `Last-Event-ID`, and
  a client that cannot send it uses `?after=`. When this process no longer knows that place (a restart, over 45 seconds away), you get `run` or `reset`.
- **A stream lasts ten minutes at most**, then the browser comes back.
- **Any replica answers** when they share a Postgres. With SQLite, news stay in the process that runs the workflow; from another one, the run
  is read again every 15 seconds.
- A step that calls a workflow only says when it ends: while a step with its path before the `:` runs, it is running. So does a wait: the run
  says `waiting`.

## The nodes a workflow can use

`GET /__blok/api/v1/nodes` finds nodes in one search, whatever they come from: `?q=` takes words (each must be found), `?from=` keeps some sources
(`project,builtin,block,catalog`), and `?skip=` and `?limit=` (50, at most 200) page through the `total`. The best hits come first, and between equals
the project's own.

| Field | What it is |
|---|---|
| `id`, `title`, `family`, `icon`, `description` | The title and the icon are the contract's (`"title"`, `"icon"`); without a title, the id's own words. |
| `source` | `kind`, and the block or connector's `name` and `version`. |
| `connections` | Each `handle` and `provider`, and whether that connection is set (`connected`), never what it holds. |
| `effects`, `implements`, `uses` | What it changes, the interface it provides and how many steps here call it. |
| `add` | The command that adds a node the project does not have. |

BLOK's catalog is fetched the first time somebody asks, and only under `blokctl dev`: `catalog` says `loading` (ask again in a moment), `ready`,
`unreachable` or, on a server, `off`. `BLOK_CATALOG` points at another one.

`GET /__blok/api/v1/nodes/<id>` answers one with its whole `contract`, `leavesAChange` (a step that calls it wants an `undo`), `usedBy` (the steps, by
workflow and place) and `facts`: its files, the block it was added from, its `tests` (each case, and the `last` run of `blokctl test` here) and
whether it was `proved`. `"stale": true` means that its files changed since. A node to be added has `fields` instead: what each connection asks for.

## What is wrong with a workflow

`blokctl check --json` prints `ok` and `problems`, and `POST /__blok/api/v1/check` answers the same for a workflow somebody is still writing. Its
body is `{ "file": "workflows/v1/orders/create/create.json", "text": ".." }`, with the whole file in `text`. Nothing is written: the draft and the
workflows that call it are checked on the nodes, queries and templates of the app that runs.

| Field | What it is |
|---|---|
| `code` | What kind of problem it is, for a program: `unknown-node`, `wrong-type`, `missing-connection`, `no-undo`, ... It is never renamed. |
| `severity` | `error`: the app does not load with it. `warning`: it does. |
| `workflow`, `at`, `step` | The workflow, the entry's JSON pointer in the file and the step it is or is inside. Without `at`, it is in the workflow itself. |
| `field` | The field in that entry (`inputs.to`, `if`), or in the workflow (`trigger.http.path`). |
| `file`, `lines` | Where to look. |
| `node` | The node, when it is in a contract or a handler. |
| `message`, `suggestion` | What is wrong, and what to do. |

- **Queries that are not saved yet** go beside the workflow, by name: `"queries": { "orders/one": "SELECT .." }` for `queries/orders/one.sql`. The
  other workflows that run a query you changed are checked too.
- **A draft that is fine may still have a problem in the database.** The columns a query returns are only known to `blokctl check`, which applies the
  migrations on a scratch database.
- **`at` counts the entries of the file.** The graph also counts the step an `access` rule puts first, its `fromAccessRule` block.
- **On a failure, `blokctl check --json` prints the report on stderr**, after `error [workflow_check_failed]: `, and ends with 1.
- In a project of services the report has one for each of them under `services`.

## Writing a workflow

Only `blokctl dev` writes, and only for who has its key: each start makes a new one in `.blok/studio.secret.json`, sent in the header
`x-blok-studio-key`. An app under `serve` answers `read_only`, since a workflow reaches it through Git. `blokctl studio serve` writes in the
project's repository instead, when it knows it: see [Publishing](#publishing-what-was-saved).

| Route | What it does |
|---|---|
| `GET /files/<file>` | The `text` and `hash` of `workflows/v1/orders/create/create.json`, and its `draft`. |
| `PUT /files/<file>` | Saves it. `text` is the whole workflow, `base` the `hash` you opened (none for a new file), `draft` the hash of the draft it came from. |
| `GET /drafts`, `PUT` and `DELETE /drafts/<file>` | Work that is not saved yet, with the same body. `DELETE` takes `?draft=<its hash>`. |
| `POST /changes` | `{ "action": "move", "file", "to" }`, `copy` or `delete`. With `"dryRun": true` it only lists the files. |
| `GET` and `PUT /layout/<file>` | Where the blocks are on the canvas: any JSON object, kept in `studio/layout/`. |

- **Only what you changed is changed in the file.** Order, spaces and fields the Studio does not know stay. `"exact": true` writes `text` as it is.
- **`409 file_changed`**: somebody changed the file since you opened it. `409 draft_changed`: another window has a newer draft. Nothing was written.
- **A move edits whoever calls the workflow**, and `blok.json`. `byHand` lists the lines of code that name it, for you to change. Runs that already
  started keep the workflow they started with, under its old name.
- **A delete is refused with `in_use`** while others call it, unless you send `"force": true`. The files go to `.blok/studio/trash/`.
- **The queries of a workflow are saved with it**, all or nothing: `"queries": { "orders/one": { "text": "SELECT ..", "base": null } }`, where `base`
  is the `hash` you opened (`GET /source/queries/orders/one.sql`) and `null` makes a new file. `409 query_changed`: the file is not what you opened.
  `422 bad_query_name`: the name leaves `queries/`. A draft takes them the same way.
- Only JSON workflows are written. Check a draft with `POST /check` before you save it: `dev` keeps the last app that loaded.

## Asking for a workflow in words

The person says what they want and a model of **their own account** writes the workflow. What comes is a proposal: nothing is written until somebody
saves it. `blokctl dev` has these routes, and so has a published Studio that [edits through Git](studio.md#asking-in-words); they need the permission
`edit`.

| Route | What it does |
|---|---|
| `GET /ai/key` | `{ "set": false }`, or the `provider`, `model` and `apiBase` that are kept. Never the key. `keptIn` says where it is: `computer` under `dev`, `browser` in a published Studio. |
| `PUT /ai/key` | Keeps `{ "provider": "anthropic" or "openai", "apiKey", "model", "apiBase" }`. `openai` is any service with that API, one on this machine included (`"apiBase": "http://127.0.0.1:11434/v1"`), which may go without a key. |
| `DELETE /ai/key` | Forgets it. |
| `POST /ask` | `{ "file", "text", "words" }`: the workflow as it is on the screen and what to do. Answers the whole new `definition`, the `problems` that `POST /check` would list, and the `usage` in tokens. |

- **`can.ask` of `GET /about` is false without a key**, and the Studio then does not offer it.
- **The answer may be `{ "needs": { "kind": "connector", "name": "slack" } }`** (or a `node`): the project lacks it. Bring it with a plan and ask again.
- **The model is told names and contracts**: nodes, workflows with their description and `input`, queries with their parameters and columns, templates and connections.
  A text somebody wrote in the open workflow goes as `«kept:1»` and is put back in the answer. Runs, connection values, `.env` files and the
  text of a query are never read for it. What you write in `words` goes as you wrote it.
- **Under `dev` the key is kept in `~/.blok/studio-ai.json`**, for this person alone and outside every project. **A published Studio keeps none**: `PUT`
  answers a cookie with the account sealed for this person, which no script reads and which lasts 30 days. It is sent only to the address it was given for.
- **One ask at a time** (`409 already_asking`), and each stops by itself: 16 answers of the model, 60,000 tokens written or 6 minutes. Closing the
  request stops it too.
- **An answer that takes over 15 seconds starts with spaces**, so that no proxy gives up on it, and its status is then 200 even when it fails: look for
  `error` in the body.
- In a published Studio the model never answers `needs`, since nothing is brought in there, and it is not told the templates nor the columns of a query. Eight
  people ask at once at most, three of them in one project (`409 studio_busy`).
- **A conversation takes 4 MB at most**, counted here whatever the provider says, and one answer 32 calls (`ai_too_long`).
- Errors: `invalid_ai_account`, `no_ai_key`, `ai_key_refused`, `ai_model_unknown`, `ai_limit`, `ai_refused`, `ai_declined`, `ai_too_long`, `ai_unavailable` (502), and
  `nothing_proposed`, whose `message` is what the model said instead.

## Writing a query

| Route | What it does |
|---|---|
| `GET /queries` | The files under `queries/`: `name`, `file`, `params`, the tables each `reads` and `writes`, and `usedBy`, the workflows that run it. |
| `POST /queries/check` | `{ "text": "SELECT .." }`: its `params`, and the `problem` the database finds, or `null`. It runs nothing. |

A `problem` has a `kind` (`table`, `column`, `syntax`, `dollar` for a `$1` in place of `:name`, or `other`), the `line`, the `name` that does not
exist, the `table` when it can only be one, a `suggestion` when a name is close, and the database's own `message`.

## Bringing something new into the project

A new node, one of the catalog, a connector, a recipe, a block: each is a **plan** first. The terminal's own command runs in a copy of the project,
so what the terminal refuses is refused here with the same code and words. Only `blokctl dev` makes plans, and `POST` and `DELETE` need its key.

| Route | What it does |
|---|---|
| `GET /catalog` | The `blocks` (with `adapters` and the parts of `with`), `connectors` and `recipes` there are. `has` is the version the project has. A recipe has its `titles` by language (`pt-BR`) and its `workflows`, each with `name`, `triggers` and `shape` as `GET /workflows` gives them. |
| `GET /languages` | Each language a node may be written in, whether it is `ready` here, and `installInstruction` for what is missing. |
| `POST /plans` | Makes a plan. Nothing in the project changes. |
| `GET /plans`, `GET /plans/<id>` | The last 20, and one with its `files`, what the command `said` and what `blokctl check` says of the result (`check`). |
| `GET /plans/<id>/files/<file>` | One file of it: `before`, `after` and the `diff`. |
| `PUT /plans/<id>/files/<file>` | Writes `{ "text" }` in one of its files before you apply it, and checks the plan again. |
| `POST /plans/<id>/apply` | Writes all its files, or none. |
| `POST /plans/<id>/undo` | Puts all of them back as they were, or none. |
| `DELETE /plans/<id>` | Forgets it. An applied one stays in the project and cannot be undone any more. |
| `GET /source/<file>` | The `text` and `hash` of a file of the project, to edit it. One that holds secrets does not exist here. |

```json
{ "do": "newNode", "node": "loyalty/points@1", "runtime": "nodejs" }
{ "do": "addNode", "node": "text/slugify@1" }
{ "do": "addConnector", "name": "slack" }
{ "do": "addAccount", "name": "mail", "connector": "gmail" }
{ "do": "addRecipe", "name": "crud-api" }
{ "do": "addBlock", "name": "@blok/auth", "adapter": "sql", "with": ["magic-link"] }
{ "do": "settings", "set": { "retention.age": "60d", "defaults.timeout": null } }
{ "do": "upgrade" }
{ "do": "write", "files": { "nodes/v1/points/points.mjs": { "text": "...", "base": "<the hash you opened>" } } }
```

- **`write` is for a node's contract, code and test**, queries, templates, schemas, `dashboards/<name>.json`, `alerts/rules.json` and migrations that
  are new. A dashboard or a rule that could not be read is refused with `invalid_file`. `null` in place of a file deletes it.
  `blok.json`, `blok.lock` and secrets are refused with `not_writable` or `invalid_input`.
- **`409 changed`**: a file changed since the plan, or since you opened it. `files` (or `file`) names it, and nothing was written.
- **`addAccount`** writes a [connected account](connected-accounts.md) in `blok.json`, as `blokctl connection connect --no-sign-in` does. A connector of
  `GET /catalog` that people sign in to has `account`: the `client` connection to fill in first and its `fields`. After the plan is applied,
  `POST /connections/<name>/connect` answers where to sign in, with no new start of the app.
- **`from`** on a file says which connector or node it came from, as it was published. Without it, somebody wrote or changed it.
- **`resetDatabase`** after an undo: a migration of the plan ran already in the dev database. `blokctl db reset` makes it again without the table.
- **`installPackages`**: the plan changed `package.json`, so run the install of your package manager.
- **`restart`** after an apply or an undo: the parts of `blok.json` the process read only as it started (`observability`, `edge`, `connections`,
  `realtime`), or `blok` for a new release. Start `blokctl dev` again. The rest counts at once.
- **`access`** goes in a recipe or a block when the project has access rules, as `--access` does in the terminal.

## Moving to a newer BLOK

`{ "do": "upgrade" }` fetches the newest `blokctl` (or `"to": "3.1.0"`), checks its SHA-256 and runs its `upgrade` in the copy. The plan has `release`,
what to know first in `said`, and each file.

- **Your edits and the release's are joined line by line.** Where both changed the same lines, the file has `"conflict": true`, and
  `GET /plans/<id>/files/<file>` answers `conflict` with the two versions, `mine` and `theirs`, the rest joined in both. Send the text you want with
  `PUT`. Until then `apply` answers `409 unresolved` and writes nothing.
- **`proposed`** lists files you moved or deleted that the release changed. Its version goes to `.blok/upgrade/`, as in the terminal.
- **Applying also puts the new `blokctl` in the place of the old one** (`"blokctl": { "installed": true }`). When it cannot, `why` says so, and
  `blokctl upgrade` in the terminal does it.

## What the project is set to

`GET /__blok/api/v1/settings` answers under `dev` and `serve`. Only `dev` changes one, with `{ "do": "settings" }`.

| Field | What it is |
|---|---|
| `settings` | Each with `key`, `value`, `from` (`blok.json`, `default` or the variable that sets it), `editable` and `counts`. |
| `counts` | When a new value counts: `now`, `published` (only an app that is published does it, such as deleting old runs) or `restart`. |
| `restart` | What changed in `blok.json` since the process started that waits for a new start. |
| `blok` | The release `running`, the one the `project` is on, and the `newest`, when it is known and newer. |
| `database`, `workers`, `journalSealed` | `sqlite`, `postgres` or `memory`; whether queues, crons and retries run here; whether the journal is sealed. |
| `alwaysHidden` | The names hidden from logs and Studio, before the ones in `redact`. |

## Publishing what was saved

Where Studio is a process of its own and [knows the project's repository](studio.md#editing-a-published-app), the routes above write a commit on the
branch `blok-studio/<branch>` (the answer says which in `commit`). `can.publish` is then true, and `can.build` and `can.try` are false: only workflows
are edited there.

| Route | What it does |
|---|---|
| `GET /publish` | What waits: `head` (null when nothing does), `files`, `commits`, `problems`, the repository's `tests`, the open `pull`, `conflict`, and the `ways` it may be published. |
| `GET /publish/files/<file>` | One file `before` and `after`, and its `diff`. |
| `POST /publish` | `{ "head", "how"?: "pull_request" or "merge", "message"?, "anyway"? }`. Without `how`, as the project says. |
| `DELETE /publish?head=<head>` | Goes back to what is deployed, with one more commit, and closes the pull request. |

- **`head` is what you looked at.** If somebody saved since, the answer is `409 head_changed` and nothing was published.
- **`409 not_ready`** refuses a merge while a workflow has an error or the tests failed or still run; `"anyway": true` goes on. A pull request is never
  refused for that.
- `409 branch_protected` and `only_pull_requests` ask for a pull request, `publish_conflict` says that the deployed branch changed in the same place,
  and `502 git_away` or `git_refused` that GitHub did not answer or did not take the token.

## The versions of a workflow

Under `blokctl dev` they are the commits that changed its file. Under `serve` they are releases: when a server starts with another project than the
last one, it writes it in the app's database.

| Route | What it answers |
|---|---|
| `GET /history?workflow=<id>` | Its `versions`, the newest first: `version` (a number), `atMs`, `by`, `message` and `commit`. `source` is `git` or `releases`. |
| `GET /history/version?workflow=<id>&version=3` | The `text` and the `definition` it had. |
| `GET /history/compare?workflow=<id>&from=3&to=5` | What changed, block by block. Without `to`, up to what is there now. |
| `POST /history/restore` | `{ "workflow", "version" }`: that version as a draft, under `blokctl dev`. Nothing runs it until you save it. |
| `GET /releases`, `GET /releases/<number>` | Each release with how many workflows, nodes and files changed, and what one had. `?before=<number>` for older ones. |
| `GET /releases/compare?from=3&to=5` | What changed in the whole project: each workflow's blocks, each node's contract and whether its `code` changed, each file. |

```json
{ "changes": [
  { "change": "changed", "block": "paid", "at": "/steps/1",
    "fields": [{ "field": "wait.timeout", "before": "15m", "after": "30m" }] },
  { "change": "added", "block": "receipt", "at": "/steps/2" },
  { "change": "removed", "block": "coupon", "at": "/steps/1" }
] }
```

- **A block that only changed place is `moved`**, not removed and added. A renamed one is another block.
- **A workflow deleted since** is asked for by its file under `dev`: `workflow=workflows/v1/orders/create/create.json`.
- **Rust and TypeScript.** A release has them drawn, with no compiler. Git has only their text, so `changes` is `null` and `before` and `after` are there.
- **No secret is kept**: a release has the workflows, the contracts and the hashes of the other files, never `.env`, a connection or a variable's value.
- **Who published it.** `serve` reads the commit of the folder, or what `blokctl cloud deploy` put in the upload. A CI that builds an image without `.git`
  sets `BLOK_RELEASE_COMMIT`, `BLOK_RELEASE_BY` and `BLOK_RELEASE_MESSAGE`.

## Trying a workflow out

`POST /try` runs a workflow while somebody still writes it, under `blokctl dev`, with the key of [writing a workflow](#writing-a-workflow). The
file stays as it is and the app keeps running its own version. The nodes, connections and database are the real ones of that `dev`.

```json
{ "file": "workflows/v1/shop/order/order.json", "text": "{ .. }", "request": { "body": { "who": "ana" } }, "until": "charge" }
```

| Field | What it does |
| --- | --- |
| `request` | The request written out: `{ body, query, params, headers }`. |
| `case` | Or the name of a case in the workflow's `<name>.test.json`. Only its request is used, not its connections, setup or expectations. |
| `run` | Or the id of a run, for its request. With none of the three: the run of `from`, else the last real run. |
| `auth` | Who calls: `{ "subject", "roles"?, "tenantId"?, "scopes"? }`. Needed when the route needs a sign-in and the request does not say who. |
| `until` | Stop once this step ended. When its `if` or its branch leaves it out, the try stops there too. |
| `from` | `{ "run", "step" }`: start at a step, with what that run returned before it. No earlier step is called again. |
| `pins` | `{ "<path>": <output> }`: outputs that stand for steps. For an event wait, the payload of its signal. |
| `confirm` | The steps that may act outside the app. |
| `queries` | Queries that are not saved yet, as `POST /check` takes them. |

Steps go by their `path`, as in a run. The answer is that of `GET /runs/<id>`, on the draft (`workflowFrom: "draft"`), with:

- `run.try: true`, and `run.status: "stopped"` when it did not go to the end. `stopped` is `{ "at", "why" }`: `until`, `event` (a wait for an event
  that has no pin), `secret` (the step reads a secret the real run no longer has: write the request or pin the step) or `effect`.
- `given` on a step whose node was not called: `pinned`, `earlier` or, on a wait for a time, `skipped`. A try never waits.

**It asks before it acts outside.** When a step on the way sends an e-mail, charges a card, calls a service with anything but `GET`, writes another
database, or queues work, nothing runs and the answer is 409 `needs_confirmation` with `effects: [{ step, node, effects }]`, undos and `onError`
included. Ask again with those steps in `confirm`, or pin what they return. The project's own database is written without asking: it is the one of `dev`.

A try is no run of the app: it is not durable nor retried, no metric counts it, no alert hears of it, and it is in no list of runs: read it by its id. If it fails,
its own steps are undone as in a run, never those of `from`. If it stops, nothing is undone, except inside a `transaction` block, whose writes are
taken back. Closing the request ends it.

Other refusals: `draft_has_problems` (with `problems`, as `POST /check` gives them), `no_request` (it never ran), `needs_auth`, `invalid_request`,
`unknown_step`, `case_not_found`, `run_not_found`, and `output_not_kept`, with the `steps` whose output that run does not have: pin them, or start earlier.

## Running the tests

Studio runs the project's tests as the terminal does: `blokctl dev` starts `blokctl test` or `blokctl prove` again in the project's folder, so the
results are the same, and a test that hangs takes nothing of the app with it. Starting, stopping and writing a case need the key of
[writing a workflow](#writing-a-workflow). One run at a time: another answers 409 `tests_running` with its `run`.

| Route | What it does |
| --- | --- |
| `GET /tests` | `files`: each node and route with its `cases`, `properties`, `proof`, and `last` (`ok`, `failed`, and `stale` when it changed since). `untested`: the nodes with no test. `runs`: the last 20 of this `dev`. |
| `POST /tests` | Starts a run and answers 202 with its `id`. |
| `GET /tests/runs/<id>` | Its `state` (`running`, `passed`, `failed`, `error` when it could not run, `cancelled`), how many `passed` and `failed` of the `total`, and its `events`; `?after=12` leaves out the first 12. |
| `GET /tests/runs/<id>/live` | The same events as server-sent events, as they happen. A client that comes back goes on from its `Last-Event-ID`. |
| `DELETE /tests/runs/<id>` | Stops it. Its last event is then `end` with the code `cancelled`. |
| `POST /tests/cases` | Writes a request the app had as a case of the workflow's test. |

`POST /tests` takes a `kind`:

| `kind` | In the terminal | Also takes |
| --- | --- | --- |
| `cases` | `blokctl test` | `only`: words of ids or files |
| `properties` | `blokctl test --properties` | `only`, `seed`, `cases` |
| `faults` | `blokctl test --faults` | `workflow`, and its request: `request`, `case` or `run`, as `POST /try` takes them (without one, the last real run's, else an empty one); `auth`, a subject |
| `proofs` | `blokctl prove` | `only` |

A `fault` event's `outcome` says its `fault` in one word (`crashBefore`, `crashAfter`, `stepTwice`, `loseLease`, `fail`, `cancel`, `undoTwice`), the
`step` it met by its key in the run, and its `problems`: none when the run kept every promise.

The events are the lines `--live` prints in the terminal: `start` (with the `total`), `file`, then one `case`, `fault` or `proof` for each result, and
`end`, with `ok` and the `report` that `--json` prints, or the `code` and `message` of what kept the tests from running.

**A case from a request.** `{ "workflow": "workflows/shop/order@1", "name": "a vip orders" }` takes the last real run, or the one in `run`, and adds the
case to `<name>.test.json`, which it makes when there is none. It expects the status that run answered, when the run says it; send `expect`, as a test
file writes it, to hold it to more. A `request` in place of `run` (`{ "body", "query", "params", "headers" }`, as `POST /try` takes it) is one
written for the test, and goes to the file as it is. The file goes to Git, so it gets no secret: what the project hides reads `[REDACTED]`, and only the headers and
cookies the workflow reads by name are written. The answer lists the hidden places in `hidden`; give made-up values in
`"fill": { "/body/password": "made up" }` when the route needs one. What is not a secret by its name is written as it was sent, names and e-mails
included. Refusals: `case_exists`, `no_request`, `needs_auth` (say who in `auth`), `case_not_supported`, `no_route`, `test_file_broken`.

## Connections

What the app's nodes sign in to other services with. A value goes in and never comes out: every answer names fields, never what they hold.

| Route | What it does |
|---|---|
| `GET /connections`, `GET /connections/<name>` | Each connection, the ones a workflow names and nobody gave included. |
| `PUT /connections/<name>` | Writes a value: `{ "fields": { "apiKey": "sk_.." }, "keep": ["region"] }`. The whole connection becomes this; `keep` names the fields that stay as they are. |
| `POST /connections/<name>/test` | Calls the service once, reading only, and answers `ok`, or the `error` of the service. `{ "inputs": { .. } }` gives what its connector asks for (422 `needs_inputs` names it), and nothing else. |
| `DELETE /connections/<name>` | Takes it away. When workflows use it, 409 `in_use` with `usedBy`; `?force=true` does it anyway, and their steps fail with `missing_connection`. |
| `GET .../versions`, `GET .../reads` | Its versions and who read it, where the store keeps them. |
| `POST .../connect`, `POST .../disconnect` | Signs an account in or out ([connected accounts](connected-accounts.md)). |

A connection says:

| Field | What it is |
|---|---|
| `state` | `ok`, `missing` (a node needs it and nobody gave it; one that every node calls `optional` is not listed), `refused`, or a state of an [account](connected-accounts.md#when-an-account-stops-working). |
| `asks` | The fields to fill in: `name`, `about`, `optional`, `secret` and whether one is `given`. |
| `usedBy` | The workflows that name it. |
| `refused` | `null`, or since when (`sinceAtMs`), the last time, the `code`, and in `stopped` each workflow and step it stopped, with the last run. |
| `budget` | What is spent of its budget (blok.json `budgets`): `limit`, `used`, `perMs`. `null` without one. |
| `canTest` | Whether its connector says how to test it. |

- **`refused` comes from the app's own calls.** A step whose service answered `unauthorized` marks the connection, for every replica, and the next step
  that gets through takes the mark away. BLOK never calls a service only to know. A key that nobody used since it broke still reads `ok`: test it.
- **`forbidden` marks nothing.** It may be about the one thing that was asked for.
- **`asks` and the test come from the catalog.** `blokctl add connector` and `blokctl upgrade` keep them in `blok.lock`. For a node you wrote, `asks` lists
  the fields the connection already has.
- **A test may ask first.** 422 `needs_inputs` lists in `ask` what only you know (a spreadsheet's id): send it in `inputs`. 409 `needs_confirmation`
  says in `cost` what the service charges: send `"confirm": true`. 409 `no_test` says why there is none.
- **Where it is written.** With `"connections": { "store": "db" }`, in the app's database, as a new version. Under `blokctl dev` without it, in
  `.blok/connections.secret.json`, and the next step uses it with no restart. What the environment sets (`BLOK_CONN_*`) is changed there (`conflict`).
- Under `dev`, what changes something needs the key of [writing a workflow](#writing-a-workflow).

## The app's tables

`GET /__blok/api/v1/tables` lists the tables of the app's database, without BLOK's own: `name`, the `block` whose migration made it (or `null`),
`rows`, and the workflows that write (`writes`) and read it (`reads`), found in the SQL of its queries and handlers. `rows.sure` says how good the
count is: `exact`, `guess` (the database's own, for a big table) or `atLeast` (counting stopped at 10,000). `GET /tables/:table` adds the
`columns`: `type`, `kind`, `nullable`, `key`, `pointsTo` and `hidden`.

The rows need the permission [`seeTables`](studio.md#on-a-server):

```bash
curl -s "$api/v1/tables/orders/rows" -H "authorization: Bearer $KEY" -H 'content-type: application/json' \
  -d '{"filters": [{"column": "state", "op": "is", "value": "paid"}], "order": {"column": "total", "down": true}}'
curl -s "$api/v1/tables/orders/row" -H "authorization: Bearer $KEY" -H 'content-type: application/json' -d '{"key": {"id": "42"}}'
```

- **It is a POST so that no value goes in an address**, which proxies and logs keep. Nothing is written.
- **A page** is 50 rows, the newest key first; `from` skips that many. `cells` follow `columns` as texts, `null` when empty, and `more` says whether
  there is another page. `names` has what each foreign key points to is called, `cut` the columns whose value goes on.
- **`op`** is `is`, `isNot`, `contains`, `over`, `under`, `empty` or `filled`, up to 8 filters. A JSON or binary column takes only the last two.
- **One row** comes with its values whole and `links`: the rows of other tables it points to and that point to it.
- **What is hidden is not there.** A secret column is not in `columns`, and a filter or an order by it answers 400.
- **Refusals:** 409 `no_tables` where Studio has no hand on the app's database (`studio serve --tickets`), 504 `table_too_slow` after 2 seconds, 400 `table_bad_value` for a value the column cannot hold, 403 `forbidden` with what it `needs`.

Each of the two is in the record, as `/tables/orders/rows?by=state`: the columns looked by and never the values.

## Finding anything

`GET /__blok/api/v1/search?q=checkout` looks in one go through what the app has. Each kind answers its best `hits` and how many there are (`total`):

| Kind | Found by |
|---|---|
| `workflows` | Name, what starts it (`/checkout`, a queue), description. |
| `blocks` | The name or the node of a step, with the `workflow` and `at`, its place there. |
| `nodes` | What the app has and what comes with BLOK. The catalog is in [`GET /nodes`](#the-nodes-a-workflow-can-use). |
| `runs` | Id, number (`#4821`) or the value of a tag. |
| `connections` | Name or provider. |
| `actions` | What can be done from anywhere, as `workflow.new` or `runs.stuck`. Only what this server lets you do; with no `q`, all of it. |

Every word must be found. `?in=workflows,runs` looks only there, and `limit` (8, at most 50) is for each kind. One that could not be read is named in
`failed`, and the others still answer.

## What needs a look

`GET /__blok/api/v1/notices` lists what is wrong or new at this moment, the worst first, with `unread` for a badge:

```json
{ "id": "run_stuck:run_81", "kind": "run_stuck", "level": "problem", "count": 2, "read": false,
  "title": "A run of workflows/orders/pay@1 is stuck: an undo failed.",
  "to": { "run": "run_81", "workflow": "workflows/orders/pay@1" } }
```

| `kind` | When | `to` |
|---|---|---|
| `run_stuck` | An undo failed. One notice a workflow. | `run`, `workflow` |
| `connection` | One that a workflow uses is missing, refused, expired or about to. | `connection` |
| `queue_dead` | A queue has dead letters. | `queue` |
| `stream_failing` | A record keeps failing, and the ones after it wait. | `stream`, `group`, `partition` |
| `schedule_late` | A time passed and no worker started it. | `schedule`, `workflow` |
| `alert` | An alert fires, unless it is silenced. | `alert`, `fingerprint` |
| `certificate` | One of the edge expires soon. | `edge` |
| `release` | Another version of the project was published, for a week. | `release` |
| `not_reloaded` | Under `blokctl dev`: a file was saved with an error, and what ran before it still runs. | `file`, `line`, `message` |
| `client_off` | Under `blokctl dev`: the server of the app's pages did not start. | `client`, `message` |
| `blok` | Under `blokctl dev`: a newer BLOK is out. | `blok` |

- **Nobody closes a notice.** It is gone when its problem is, and the same trouble coming back later is a new one, unread.
- **Reading is per person.** `POST /notices/read` marks all of them, or `{ "ids": [..] }`; with `"read": false` they are unread again.
- **`failed` names what could not be looked at.** With something there, an empty list does not mean that all is well.

## Pausing a workflow

`GET /__blok/api/v1/pauses`, and `PUT` and `DELETE` of `/pauses/<workflow>`: see [Pausing a workflow](pausing.md). A paused one says so in
`/workflows`, `/workflows/<id>` and `/map`: `"paused": { "by", "reason", "sinceMs" }`. A block that is turned off has `"off": true`, and so does its
step in a run.

## Queues, streams and schedules

| Route | What it answers |
|---|---|
| `GET /queues`, `GET /queues/<queue>/dead`, `POST /queues/<queue>/retry` | Each queue, its dead letters, and putting them back (`{ "ids": [..] }` or `{ "all": true }`). |
| `GET /dead-letters` | The newest dead letters of every queue: the `payload`, the `error` and the `runId` its tries made. |
| `GET /streams` | Each stream with its `groups`: the workflow that reads it, its `lag`, and per partition the offset, the worker and the failing record's error. |
| `GET /streams/<stream>/records` | The newest records. With `?partition=0&from=120`, the ones from that offset on. |
| `POST /streams/<stream>/groups/<group>/move` | Puts a group somewhere else: `{ "to": "earliest" }`, `"latest"`, `{ "offset": 12 }` or `{ "time": "2026-03-02T15:00:00Z" }`, with an optional `partition`. |
| `GET /schedules?next=5` | Each workflow with a cron: its `next` times, its `lastRun`, and `late` when a time passed and no worker started it. |

- **Send a move with `"dryRun": true` first.** It answers how many records run `again` and how many it `skips`, and moves nothing. Without it the
  answer is the same and the group is moved. A record in flight may still finish.
- **An offset past the end is refused** (`offset_past_the_end`): the group would skip records nobody wrote yet.
- With segment files (`BLOK_STREAM_SEGMENTS_DIR`), a number may be a little above the truth, since it counts offsets there.
- **`started: false`** in a schedule means that no worker of this database looked at it yet. Run `serve --workers` or `dev --workers`.
- **Moved back, a record runs as a new run**, so what its workflow writes or sends happens again.
- Values pass the same redactor as a run's.
