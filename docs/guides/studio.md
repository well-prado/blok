# Studio on your computer

Studio shows a project's workflows and runs in the browser. One command starts the app and opens it:

```bash
blokctl studio              # with blokctl installed
npx blokctl@next studio     # nothing installed: Node.js is enough
```

The second one needs the npm package, which starts with the first BLOK 3 release published there: until then `npx blokctl` is BLOK 2.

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
| The link instead of a browser | `blokctl studio --no-open`, or `BROWSER=none`. Over SSH, and on a Linux with no desktop, it only prints the link. |
| Another browser | `BROWSER=firefox blokctl studio`. |
| Studio beside a `dev` you start yourself | `blokctl dev --open`. |
| A project of [services](../architecture/adr-0038-services-and-distributed-traces.md) | Run it at the root: every service starts and the first one's Studio opens. |

What to do there once it is open: [Working on a workflow in Studio](studio-workflows.md).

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
| `edit` | Connections and dashboards. |

Without `--can` a key has all four, and only such a key makes and cancels others in Studio. None outlives the one that made it.

Every action is recorded before it is done, with who did it and how it ended, and an action that cannot be recorded is not done.
`GET /__blok/api/v1/audit` reads the record, which keeps 400 days. An action with no answer there is one whose server stopped halfway: look at what
it was about. Ten wrong keys from one address in 15 minutes, and that address waits for the rest of them.

A token with the scope `blok:studio` still opens Studio as before, for everything but the keys. See [Observability](observability.md).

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
- **It writes no file.** Editing is for `blokctl studio` on your computer.
- Give it the app's `BLOK_JOURNAL_KEY`, when the app has one: without it Studio cannot read the runs nor hand over an action.
- It shows no log lines or panels of an app that keeps its own (`obs add --backend blok`): those are on the app's disk.
- While it is open, a Postgres that sleeps when nobody uses it (Neon) stays awake.
