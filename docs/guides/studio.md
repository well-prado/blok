# Studio on your computer

Studio shows a project's workflows and runs in the browser. One command starts the app and opens it:

```bash
blokctl studio              # with blokctl installed
npx blokctl@next studio     # nothing installed: Node.js is enough
```

Keep the `@next`: `npx blokctl` alone is still BLOK 2.

Run it inside the project's folder. Its pages come inside `blokctl`, so it works with no internet. Ctrl-C stops the app and Studio.

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl studio --port 3000 --no-open > studio.log 2>&1 &
until grep -q 'Studio:  http' studio.log; do sleep 0.2; done
curl -sf -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ada"}'
curl -s http://127.0.0.1:3000/__blok/studio > page.html

# Asked again in the same folder, it opens the one that runs.
blokctl studio --no-open > again.txt
grep -q 'already runs here' again.txt
grep -q 'http://127.0.0.1:3000/__blok/studio#key=' again.txt
kill %1 && wait %1
```

| You want | Do this |
|---|---|
| Another port | `blokctl studio --port 4000`. Without it, the first free one from 3000 on. |
| Another database, or the jobs running too | `blokctl studio --db postgres://user@localhost/shop --workers`, as `blokctl dev` takes them. An app that already runs keeps its own. |
| The link instead of a browser | `blokctl studio --no-open`, or `BROWSER=none`. Over SSH, and on a Linux with no desktop, it only prints the link. |
| Another browser | `BROWSER=firefox blokctl studio`. |
| Studio beside a `dev` you start yourself | `blokctl dev --open`. |
| A project of [services](../architecture/adr-0038-services-and-distributed-traces.md) | Run it at the root: every service starts and the first one's Studio opens. |

What to do there once it is open: [Working on a workflow in Studio](studio-workflows.md).

## The language

Studio speaks English and Portuguese. It follows the first of the two in your browser's list of languages, and English when neither is there.
To choose one yourself: **Settings**, **Studio**, **Language**. The choice stays in that browser. What is yours (names of workflows, titles, errors
your Nodes write) shows as you wrote it.

## Who can open it

Only this computer. The app listens on `127.0.0.1`, answers no other site open in your browser, and asks for a key before it changes a file, a
connection or a run. The key is new at each start. It is in the link, after `#`, where a browser does not send it to a server, and in
`.blok/studio.secret.json`, which only you can read and Git ignores. Do not send the link to anybody.

The command gives your browser a ticket and not the key, since other people on the same machine can read the arguments of a program. A ticket works
once, for a minute.

## When it does not open

- **"has no blok.json"**: the folder is not a BLOK project. Go to one, or make one with `blokctl init my-app`.
- **"This blokctl was built without Studio's screens"**: a `blokctl` you compiled. Build them first with `bun install && bun run build` in
  `apps/studio`, then build `blokctl` again.
- **"is not installed" from `npx`**: npm was told to leave optional packages out. Run it again without `--omit=optional`.

## On a server

`blokctl serve` has no Studio unless you ask for it with `--studio`. There it asks for a key. Make one for each person, in the app's database:

```bash guide-test
blokctl serve --port 8080 --studio --db sqlite:.blok/prod.sqlite?mode=rwc > serve.log 2>&1 &
until curl -sf http://127.0.0.1:8080/ready; do sleep 0.2; done

blokctl studio keys add --name Ana --can see,operate --db sqlite:.blok/prod.sqlite > ana.txt
KEY=$(head -1 ana.txt)

# What the sign-in page does with it: the browser gets a cookie and never keeps the key.
curl -sf -c ana.cookie -X POST http://127.0.0.1:8080/__blok/api/v1/session -d "{\"key\": \"$KEY\"}"
curl -sf -b ana.cookie http://127.0.0.1:8080/__blok/api/v1 | grep '"name":"Ana"'

# A script sends the key itself.
curl -sf http://127.0.0.1:8080/__blok/api/v1/runs -H "authorization: Bearer $KEY"

blokctl studio keys ls --db sqlite:.blok/prod.sqlite
ID=$(grep -o 'key_[0-9a-f]*' ana.txt)
blokctl studio keys rm "$ID" --db sqlite:.blok/prod.sqlite
test "$(curl -s -o /dev/null -w '%{http_code}' -b ana.cookie http://127.0.0.1:8080/__blok/api/v1/runs)" = 401
kill %1 && wait %1
```

The key is shown once and kept only as a hash. It lasts 90 days unless you say otherwise with `--expires 30d` or `--expires never`, and a session
lasts 12 hours. A cancelled key stops at the next request, on every replica, with every browser signed in with it.

| `--can` | What it opens |
|---|---|
| `see` | Workflows, runs, queues and connections, without the data that went through them. Every key has it. |
| `seeValues` | The data too: what each step was given and returned, logs, dead letters. |
| `operate` | Run again, stop, signal, pause, put a dead letter back. |
| `edit` | Connections and dashboards, and the workflows, when [their repository is known](#editing-a-published-app). |
| `seeTables` | The rows of the app's own tables, which hold its customers' data. |

Without `--can` a key has the first four, and only such a key makes and cancels others in Studio. `seeTables` is given by name, `--can
see,seeTables`. A key made in Studio gets nothing the one that makes it lacks, and does not outlive it.

Every action is recorded before it is done, with who did it and how it ended, and an action that cannot be recorded is not done.
`GET /__blok/api/v1/audit` reads the record, which keeps 400 days. An action with no answer there is one whose server stopped halfway: look at what
it was about. Ten wrong keys from one address in 15 minutes, and that address waits for the rest of them. Behind a network such
as Cloudflare each visitor counts alone, and all that come through one of its addresses together may send 200.

A token with the scope `blok:studio` still opens Studio as before, for everything but the keys. See [Observability](observability.md).

## The app's tables

The Tables area shows the tables your migrations and blocks make: their columns, how many rows, and which workflows write and read each one. Every
key sees that. The rows open with `seeTables`; on your computer `blokctl studio` always opens them.

- **It only reads.** To change a row, write a workflow or a migration.
- **Secrets never leave the server.** A column whose name says it holds one (`password`, `token`, `api_key`, what `"redact"` in `blok.json` adds) is
  shown with a lock, and nobody can filter or order by it. Inside a JSON value the same names come as `[REDACTED]`.
- **Every reading is recorded** with who did it, the table and the columns it was filtered by, never the values they looked for.
- **It does not weigh on the app.** A page has 50 rows, and a search that takes more than 2 seconds stops.

## Studio in a process of its own

`serve --studio` puts Studio on the address your customers use. `blokctl studio serve` starts it apart, from the same image and on the same
database, so the app has none of its routes. Turn it on when you need it and off when you do not: the app does not notice.

```bash guide-test
blokctl serve --port 8080 --workers --db sqlite:.blok/prod.sqlite > serve.log 2>&1 &
until curl -sf http://127.0.0.1:8080/ready; do sleep 0.2; done
KEY=$(blokctl studio keys add --name Bia --can see,operate --db sqlite:.blok/prod.sqlite | head -1)

blokctl studio serve --port 4000 --app http://127.0.0.1:8080 --db sqlite:.blok/prod.sqlite > apart.log 2>&1 &
until curl -sf http://127.0.0.1:4000/ready; do sleep 0.2; done

# The app has no Studio, and what is done in Studio is done by the app.
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8080/__blok/api/v1)" = 404
curl -sf -X PUT http://127.0.0.1:4000/__blok/api/v1/pauses/workflows/hello@1 -H "authorization: Bearer $KEY" -d '{"reason": "lunch"}'
curl -s -X POST http://127.0.0.1:8080/hello -H 'content-type: application/json' -d '{"name": "Ada"}' | grep workflow_paused
curl -sf -X DELETE http://127.0.0.1:4000/__blok/api/v1/pauses/workflows/hello@1 -H "authorization: Bearer $KEY"
kill %1 %2
```

- **It reads by itself and acts through the app.** Runs, queues and pauses come from the database, workflows and nodes from the files of the image.
  An action waits in the database for a `serve --workers` of the app, which does it as the person who asked. Killing Studio halfway neither loses it
  nor does it twice.
- **With no `--workers` running, the buttons are off** and Studio says why. Give `--app` (or `BLOK_APP_URL`) the app's address when it sleeps: Studio
  calls its `/ready` to wake it, then waits.
- **It listens on `127.0.0.1`.** `--host 0.0.0.0` is refused until a key exists. The port is `--port`, then `PORT`, then 4000.
- **It writes no file of the app.** Workflows are edited in the project's repository, once you say which one it is: the next section.
- Give it the app's `BLOK_JOURNAL_KEY`, when the app has one: without it Studio cannot read the runs nor hand over an action.
- Panels and log lines of an app that keeps its own (`obs add --backend blok`) are on the disk of each replica: Studio asks all of them and names
  one that does not answer. With no replica running there is nobody to ask.
- While it is open, a Postgres that sleeps when nobody uses it (Neon) stays awake.

## Editing a published app

A change made in Studio reaches the app as any other does: through Git, and then your deploy. Say where the project is, and `blokctl studio serve`
saves there:

```json
{
  "studio": { "git": { "repository": "ana/shop", "branch": "main", "folder": "services/shop" } }
}
```

```bash
blokctl connection add github --name studio-git --field token=github_pat_...
```

The connection `studio-git` (or the one `"connection"` names) holds a `token` that reaches this repository alone. On GitHub it has write access to
**Contents** and **Pull requests**, and read access to **Checks** and **Commit statuses**. Without the last two Studio cannot say how the tests went.
The other servers are in [a table below](#gitlab-bitbucket-and-github-enterprise).

1. **Save** makes a commit on the branch `blok-studio/main`, by the person who saved. Nothing that runs changes.
2. **Publish** lists what waits, file by file, with what `blokctl check` finds and how the repository's tests went.
3. **Open pull request** opens it, or **Publish** joins it to `main` at once. The app changes when your deploy of `main` ends.

| `"publish"` | How it is published |
|---|---|
| absent | By pull request, unless the person chooses to join it at once. |
| `"pull_request"` | Only by pull request. |
| `"merge"` | Joined at once, unless the person chooses a pull request. |

- **A protected branch always takes a pull request**, even when the token could go around the rule.
- **What does not load is not joined**, nor is anything while the tests run. After tests that failed, somebody has to say to publish anyway.
- **Nobody's work is lost.** Studio never forces a push. When `main` moved, it is brought into Studio's branch at the next save; when both changed the
  same place, Studio says so, and the way out is the pull request or **Discard**, which goes back to what is deployed and stays in the history.
- **Only workflows and their queries, tests and drawings are written.** A query goes in the same commit as the workflow it was written with. Nodes, settings, connections and dashboards are edited on your computer, and so is trying a
  workflow out: this Studio runs none of the project's code.
- Drafts stay in the app's database and never reach the repository.

### GitLab, Bitbucket and GitHub Enterprise

`"server"` says where the repository is, and everything above holds there too. A pull request is a merge request on GitLab.

| Where | In `"git"` | The token in the connection |
|---|---|---|
| GitHub Enterprise | `"api": "https://git.example.com/api/v3"` | As on GitHub. |
| gitlab.com | `"server": "gitlab"` | A project access token with the role Developer or Maintainer and the scopes `api` and `write_repository`. |
| Your own GitLab | `"server": "gitlab", "url": "https://git.example.com"` | The same. |
| bitbucket.org | `"server": "bitbucket"` | A repository access token that writes repositories and pull requests, or an account's API token with its email in the field `user`. |
| Bitbucket Data Center | `"server": "bitbucket_server", "url": "https://git.example.com"` | A repository's HTTP access token, with write. |

```json
{
  "studio": { "git": { "server": "gitlab", "url": "https://git.example.com", "repository": "shop/web/site", "publish": "pull_request" } }
}
```

- **GitLab protects `main` in every new project**, so Studio opens a merge request. To join at once, take the rule off the branch.
- **A rule that the token may not read counts as one that protects the branch.** On Bitbucket only who administers the repository reads them, so with
  a smaller token Studio always opens a pull request.
- **Two people who changed the same file** have a conflict outside GitHub, wherever in the file each change is: Studio joins file by file there.
- **The server speaks version 2 of Git's protocol and sends a part of a repository** (`filter`). gitlab.com, bitbucket.org, GitLab and Bitbucket Data
  Center 11 do. One that does not answers `git_unsupported`, and the repository has to be in SHA-1.
- A rule on `blok-studio/*` keeps Studio from saving (`branch_protected`).

### Asking in words

Who may edit here may also [ask for a change in words](studio-workflows.md#ask-for-it-in-words), after putting the key of their own AI account in
**Settings**. That account pays, never the app's.

- **The server keeps no key.** It seals the account and gives it to the person's browser, in a cookie that no script reads. It opens only here and for that person,
  for 30 days or until **Forget**. Another browser asks for the key again.
- What seals it comes from the app's `BLOK_SECRETS_KEY`, else from `BLOK_JWT_SECRET`, and with `--tickets` from `BLOK_STUDIO_TICKETS_SECRET`. With none of
  them, or when it changes, each person types the key again after a restart.
- **The address of the AI must be on the internet, with `https://`.** For a model in your own network, start the Studio with `BLOK_HTTP_ALLOW_PRIVATE=1`; then
  whoever edits can make it call any address in that network.
- The key goes through this server on its way to the AI, so whoever runs the server is trusted with it.
- An ask is in the record with who asked and about which file, without the words.

## One Studio for many projects

`blokctl studio serve --tickets <panel>` is the Studio of every project of a panel that already signs people in, such as BLOK Cloud. It has no
project folder and no database of its own. Each project is at `/<project id>/`, inside a frame of the panel, and nobody types a key.

```bash
export BLOK_STUDIO_TICKETS_SECRET=...   # 32 characters or more, the same in the panel
blokctl studio serve --tickets https://cloud.example.com --host 0.0.0.0 --port 4000
```

1. The page asks the window around it, and only if its origin is the panel's, with `postMessage({ type: "blok-studio:ticket" })`. The panel
   answers `{ type: "blok-studio:ticket", ticket }`. A ticket is never in an address.
2. The service trades it, server to server: `POST <panel>/v1/studio/redeem` with `Authorization: Bearer <the secret>` and
   `{ "ticket", "project_id" }`. The panel answers `{ project: { id, name, url }, who: { id, name }, can, database_url, journal_keys, ends_at }`, or
   403 for a ticket that was used, expired or is of another project, and 409 `no_database` or `own_database`.
3. The browser gets a cookie of that project alone, until `ends_at`. The page brings another ticket a minute before, and one each
   time it opens: whoever had the browser before does not count.

- **What a person may do is what the panel says**, among `see`, `seeValues`, `operate` and `edit`.
- **`edit` needs the project's repository.** The panel gives it in the same answer, and [everything above](#editing-a-published-app) holds:
  `"git": { "repository": "ana/shop", "branch": "main", "folder"?, "publish"?, "api"?, "token" }`. Make the token for that repository alone and
  short: every ticket brings a new one, and it stays in memory. Without `git`, `edit` is not given.
- **A repository elsewhere than on github.com goes in `git_server`**, never in `git`:
  `"git_server": { "server": "gitlab", "url": "https://git.example.com", "repository", "branch", "publish"?, "user"?, "ca"?, "token" }`, or `"server": "github"` with
  `"api"` for GitHub Enterprise. A Studio from before 3.0.0-beta.47 reads only `git` and would send the token to GitHub. An address in Studio's own
  network (`10.0.0.5`, `localhost`, by a name too) is refused, and so is any redirect to it. `ca` is the
  certificate (PEM) of a company's own authority, trusted for that project alone. When the server refuses the token, the page asks the panel for another
  ticket and tries once more, so a token the panel renews may end at any time.
- **Workflows and nodes come from the project's last release**, which `serve` keeps in the database, so they are what runs and not what a folder has.
- **It changes nothing of a project's tables.** An app on a BLOK older than this feature is told to publish again.
- Database addresses, keys and sessions stay in memory and out of the log. When the service restarts, the page asks for another ticket.
  Run one instance: a session is known only to the one that made it.
- Put it on the panel's own site (`studio.example.com` beside `cloud.example.com`): the cookie is `SameSite=Strict`, and a frame of another site would not send it.
- **A new ticket ends the session before it** when it is of somebody else or gives other permissions, and signing out ends the live views too.
- **The panel takes somebody out at once** with `POST /revoke` on this service, `Authorization: Bearer <the secret>` and
  `{ "user_id", "project_ids"? }` (`who.id`; every project without the list). It ends their sessions and live views and answers `{ "ended": 2 }`.
  Call it after the change is saved: a ticket being traded meanwhile opens nothing. Without the call, what is open lasts until `ends_at`.
- **An app shows once it wrote what it is**: `blokctl serve` writes its release in the database as it starts. One on a BLOK older than
  3.0.0-beta.43 answers `studio_app_too_old`, and one that wrote no release yet `studio_not_published`; the page asks to publish it again.
- **One project does not take the service from the others**: a person has 20 sessions at once (`who.id` says who), a project 200, and one more
  ends the oldest; a statement on a project's database stops after 15 seconds; a release over 8 MB of text is not shown (`release_too_large`).
- **A project's owner cannot fill its memory** by writing in their tables. A value over 1 MB is dropped as it arrives and reads as too large, and
  a statement whose answers would take about 48 MB is refused (`answer_too_large`). It counts on three quarters
  of the memory of the container (`BLOK_STUDIO_MEMORY_MB` says how much there is where the container does not). Half of that is for the open
  projects: the one used longest ago closes first, and its page comes back with another ticket. A project counts as 5 MB, 45 times the text of
  its release and 1 KB for each of its workflows, nodes and files: 75 MB for 400 workflows. One whose database gives more than it said is not
  shown (`release_too_large`). The other half is for what is opened and read: what does not fit waits up to 10 seconds, and then answers
  `studio_busy`. One person has half of it at most, whatever they have open, and opens two projects at a time; everybody together opens three. Give it 1 GB and `MIMALLOC_PURGE_DELAY=0`, which gives freed memory back to the system at
  once: 20 heavy projects read together then peak at 760 to 820 MB, and without it at up to 1 GB. With 512 MB they can still end it.
- **The disk is shared too.** Studio uses three quarters of 2 GB for the copies of the repositories (`BLOK_STUDIO_DISK_MB` says how much there
  is). To open one it needs 464 MB for a moment, and then keeps what the copy takes, up to 192 MB. When there is no room, the copy used longest ago
  goes, and is fetched from its server again when somebody works in that project: nobody's session ends and no draft is lost, since drafts wait in the
  database. When every copy is in use, the change waits 10 seconds and then answers 503 `studio_busy`.
- **A repository costs the others little.** Its copy stays on disk, so a project that edits counts as 8 MB more. It takes up to 64 MB of workflows
  and nodes, 16 MB of it workflows with their tests and drawings (`git_too_large`). A file over 2 MB, or a JSON file that would take over 16 MB once
  read (about 3,000 steps), opens nowhere and is never erased or moved (`file_too_large`). When the workflows that wait are too large to check
  together, Publish says so and asks for a pull request. Only JSON drafts are checked: one in TypeScript or Rust is for `blokctl check`.
- A run sealed under a journal key the panel does not have shows without its values.
- **Panels** count the runs in the project's database, so they work with the app asleep and need nothing turned on. They go back as far as every
  run is kept (7 days, or less with blok.json `"retention"`), and say so when the period is longer. A number of your own (`ctx.metrics`) is asked
  of the app's replicas, with `obs add metrics --backend blok`. Your `dashboards/*.json` come from the last release.
- **Connections** show how each one is, who uses it and, in the `db` store, its versions and reads. Nobody changes one here, and no value is
  opened. The panel names what it puts in the app's environment, `"connections": [{ "name", "fields": ["apiKey"] }]`; without it the screen stays
  hidden. So it does for the `cloud` store.
- **Log lines** come from the panel, for the person who asked: `"logs": { "pass" }` beside the rest of the answer, sent back in
  `POST /v1/studio/logs` (`{ project_id, pass, from, to, q?, levels?, run_id?, limit }`, answered `{ kept, lines: [{ at, stream, text, replica }],
  more? }`, newest first) and `POST /v1/studio/logs/count` (with `step_seconds?` and `by?: "level"`, answered
  `{ kept, counts: [{ at, level?, lines }] }`). Lines ask for the permission `seeValues`. Without `logs`, Studio asks the app's replicas.
- The release that says all this is one of BLOK 3.0.0-beta.44 or later. Settings are not here: they are in the project's folder.
