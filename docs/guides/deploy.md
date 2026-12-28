# Deploying an app

A BLOK app runs in production as one command, `blokctl serve`, in a container.
`blokctl deploy init` writes that container's `Dockerfile` (with the runtimes
your `blok.json` enables, and compiled-language workers built ahead of time) and
the manifests of a platform that scales it down to zero when idle.

| Target | Platform | Files |
|---|---|---|
| `keda` (default) | Kubernetes with KEDA | `deploy/keda/{deployment,service,http-scaled-object,queue-scaled-object}.yaml` |
| `cloudrun` | Google Cloud Run | `deploy/cloudrun/service.yaml` |
| `fly` | Fly.io | `fly.toml` |
| `aws-lambda` | AWS Lambda with the Lambda Web Adapter | `Dockerfile.lambda`, `deploy/aws-lambda/template.yaml` |
| `azure` | Azure Container Apps | `deploy/azure/{containerapp.json,README.md}` |
| `compose` | Docker Compose on one machine, with its Postgres | `compose.yaml` |
| `systemd` | A machine of your own ([guide](vps.md)) | `deploy/systemd/blok-<app>.service` |

Every target but `systemd` also writes `Dockerfile` and `.dockerignore`. BLOK Cloud, the
hosted option, takes the same app with `blokctl cloud deploy` ([guide](blok-cloud.md)).

## What production needs

| Setting | Why |
|---|---|
| `DATABASE_URL=postgres://...` (or `--db`) | The project database. SQLite is for development: replicas cannot share it. |
| `BLOK_DB_LISTEN_URL` | Only when `DATABASE_URL` is a pooler in transaction mode (pgbouncer, port 6543 at Supabase): the server's own address, where each replica keeps up to three `LISTEN` connections to hear the others. On Neon `serve` finds it by itself. Without it, `serve` warns at boot. |
| `BLOK_DB_REST` | Optional: the longest an idle app leaves Postgres alone (`1h` by default, `off` for never). See [below](#a-database-that-sleeps-when-nobody-uses-it). |
| `BLOK_WORKERS_URL`, `BLOK_WORKERS_TOKEN` | Only when the routes (`serve`) and the workers (`serve --workers`) are apart: lets their database sleep. See [below](#a-database-that-sleeps-when-nobody-uses-it). |
| `BLOK_JWT_SECRET` (or `BLOK_JWT_JWKS_URL`) | Verifies tokens on routes with `auth`; `serve` refuses to boot without it when a route needs it. |
| `PORT` | The port to listen on (8080 by default). |
| Connections | Each node's secrets (`mail`, `storage`, a PSP), as on your machine; never baked into the image. |
| `--workers` | Runs queues, crons and durable retries. The generated Dockerfile passes it. |

`serve` applies pending migrations at boot (under a lock, so replicas take turns),
answers `/health` (alive) and `/ready` (ready for traffic), and on `SIGTERM`
stops taking requests and finishes the ones in flight. Behind a load balancer (Kubernetes, Azure
Container Apps) it answers 503 at `/ready` and still takes requests for 5 s first, because the
balancer needs some seconds to stop sending them to a replica it removes. `BLOK_STOP_DELAY_SECONDS`
sets that time, on any platform (0: none); keep it well under the platform's grace period.

`serve` lets browsers and CDNs keep for a year the files whose name carries their content's hash: those of an Expo web build
(`entry-60f8a7d9fb5a2879efcecd7d8e67199b.js`) and those of a page app (`assets/index-B_4Xvezc.js`, as listed in Vite's `.vite/manifest.json`).
Every other file of `public/` is checked on each use.

## A database that sleeps when nobody uses it

Neon suspends a database after five minutes without a query and bills only the time it runs. An app
that runs as one `serve --workers` process lets it: 30 s after the last use, with nothing under way, it stops
asking. A request, a timer or a cron wakes the database, and queued jobs run at once as always.

The app looks for work at least every `BLOK_DB_REST` (1 hour). It needs that only for what something
else wrote while the database slept, like a row from `psql` or `blokctl rerun`; set `6h` or more to pay less.

**Routes and workers apart.** Give the server of the routes `BLOK_WORKERS_URL` (where the workers answer, on a private address) and both the same
`BLOK_WORKERS_TOKEN` (a long random text). The routes then tell the workers when there is work, and both leave the database alone
when there is none. A job queued while it sleeps runs at once. If a notice does not get through, the routes send it again every two seconds. Only if they
end before one does, the job waits for the workers' own look, at most `BLOK_DB_REST`. Any number of servers of routes may do this, up all the time or not, but one of workers: with two, the database stays awake.

These keep the database awake: more than one replica, a `serve` apart from its `--workers` without those two variables, a `channel` trigger, a
stream with a `source`, a cron every few minutes, and `observability.metrics` read by a scrape. During a rest `/ready` answers without asking
the database. Why it works this way: [ADR 0078](../architecture/adr-0078-a-database-that-may-sleep.md).

## Example: generate every target and run the production server

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl deploy init --target keda --image ghcr.io/acme/shop:1.0.0
blokctl deploy init --target cloudrun --image ghcr.io/acme/shop:1.0.0
blokctl deploy init --target fly
blokctl deploy init --target aws-lambda

test -f Dockerfile && test -f .dockerignore && test -f fly.toml && test -f Dockerfile.lambda
ls deploy/keda deploy/cloudrun deploy/aws-lambda
grep 'blokctl", "serve"' Dockerfile
grep -x '.blok/\*.secret.json' .dockerignore
grep 'path = "/health"' fly.toml
```

The image never holds `.blok/*.secret.json` or the dev SQLite file
(`.dockerignore`). Look at the `Dockerfile` before you ship it: it is yours to
change, and `blokctl upgrade` merges later versions of it with your edits.

`blokctl cloud verify` checks, offline, that the folder is an app BLOK Cloud can
deploy (a `blok.json` with a name and a runtime, a workflow, and a Dockerfile
that runs `blokctl serve`):

```bash guide-test
blokctl cloud verify
```

`blokctl cloud deploy` also refuses an app whose `"blok"` is newer than the image it builds on, which is
your `blokctl`'s own release: update `blokctl` first.

Before you build an image, run the production server locally the way the
container will: `serve` instead of `dev`, with a JWT secret (the container
sets the port with `PORT`; here `--port`). It uses `.blok/dev.sqlite`; in
production give it `DATABASE_URL`.

```bash guide-test
BLOK_JWT_SECRET=a-long-random-secret-for-tests blokctl serve --workers --port 3000 > serve.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3000/ready | grep 200
curl -s -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' \
  -d '{"name": "prod"}' | grep 'Hello, prod!'

kill -TERM %1
wait %1 || true
grep 'production' serve.log
```

## Building and shipping

```bash
docker build -t ghcr.io/acme/shop:1.0.0 .
docker push ghcr.io/acme/shop:1.0.0
kubectl apply -f deploy/keda/                       # keda
gcloud run services replace deploy/cloudrun/service.yaml   # cloudrun
fly secrets set BLOK_JWT_SECRET=... DATABASE_URL=... && fly deploy   # fly
sam build -t deploy/aws-lambda/template.yaml && sam deploy --guided   # aws-lambda
```

With handlers in compiled languages (Go, Rust, Java, Kotlin, C#, Swift, Dart),
the Dockerfile compiles each in its own build stage and ships only the workers;
`blokctl build` does the same compile on your machine to catch errors early
(see the [languages guide](languages.md)).

On BLOK Cloud: `blokctl cloud login --url https://<panel>`, then
`blokctl cloud deploy --tier hibernate` (scale to zero) or `--tier always-on`.
Connections go from `.blok/connections.cloud.secret.json`, sealed into the panel. The panel also
lists the connections and accounts the app declares, so what is missing can be filled in there.

An app needs a Postgres database there. The first deploy of an app that has none stops before anything
is created or uploaded (`database_required`) and lists what you can use; `blokctl cloud databases` lists it
any time (`--json` for a script). Run the deploy again with your choice:

```bash
blokctl cloud deploy --database managed     # BLOK Postgres, on your BLOK Cloud bill, where it is open to your team
blokctl cloud deploy --database neon        # a new one in your own Neon account (also supabase, prisma)
BLOK_CLOUD_DATABASE_URL=postgres://... blokctl cloud deploy --database external   # one you already run
```

`--database-account <id>` picks among several accounts of one kind. Later deploys need no flag. The CLI never
chooses for you, because a database may cost money.

BLOK Cloud keeps copies of the Docker Hub images that `deploy init` starts a Dockerfile from. The Dockerfile that
goes up names those copies, so a deploy does not wait on Docker Hub; the one in your folder stays as it is.

A new project goes to your personal team. `--team <name or id>` puts it in another team you can deploy to, and leaves
a project of the same name in any other team alone.

## Studio in production

[Studio](studio-workflows.md) shows what your app is doing: its runs, its queues, what failed and why. It is off in production until you ask for
it. There are three ways, and the first needs nothing:

| You want | Do this |
|---|---|
| Studio only where you write the app | Nothing. `blokctl studio` on your computer. |
| To see and act on what runs in production | `blokctl deploy init --studio`, as below. |
| No Studio in production, and its numbers elsewhere | [Observability](observability.md): metrics, logs and traces for the tools you have. |

`blokctl deploy init --studio` also writes what runs [Studio](studio.md#studio-in-a-process-of-its-own) in a process of its own, from the app's image. The app's own
files stay the same, and nothing of Studio runs until you turn it on.

```bash guide-test
for target in keda cloudrun fly azure compose systemd; do
  blokctl deploy init --target $target --studio --domain shop.example.com --image ghcr.io/acme/shop:1.0.0
done
ls deploy/keda/studio/studio.yaml deploy/cloudrun/studio.yaml fly.studio.toml deploy/azure/studio.json
grep 'profiles: \[studio\]' compose.yaml
grep -x '.env' .gitignore
blokctl edge --config deploy/systemd/edge.json --check
```

First make a key for each person, on the app's database. Studio does not start without one:

```bash
DATABASE_URL=postgres://... blokctl studio keys add --name Ana
```

| Target | On | Idle | Address |
|---|---|---|---|
| `keda` | `kubectl apply -f deploy/keda/studio/` | No replica | `studio.<domain>`, through the same interceptor as the app |
| `cloudrun` | `gcloud run services replace deploy/cloudrun/studio.yaml` | No instance | The service's own |
| `fly` | `fly deploy -c fly.studio.toml --ha=false` | Stopped | `<app>-studio.fly.dev` |
| `azure` | The `PUT` of the app, with `deploy/azure/studio.json` | No replica | The container app's own |
| `compose` | `docker compose --profile studio up -d studio` | 60 MB | `127.0.0.1:4000` |
| `systemd` | `systemctl start blok-<app>-studio` | 60 MB | `127.0.0.1:4000`, or `studio.<domain>` through [BLOK's edge](edge.md) |

- Fill in what the file leaves between `<` and `>`, such as the app's address: Studio calls it to wake an app that sleeps.
- An app that sets `BLOK_JOURNAL_KEY` gives it to Studio too.
- On **AWS Lambda** there is nothing to run it on. Open it on your computer: `DATABASE_URL=postgres://... blokctl studio serve` in the app's folder.
  You see the runs. Buttons stay off, since a function has no workers.
- From another machine, reach a Studio on `127.0.0.1:4000` through SSH: `ssh -L 4000:127.0.0.1:4000 <server>`.

Ana opens `https://<Studio's address>/__blok/studio/` and signs in with the key. What each permission opens, and how to cancel a key:
[Studio on a server](studio.md#on-a-server).

- **Use HTTPS**, which Cloud Run, Fly and Azure give you. On Kubernetes it is your ingress.
- **Close the tab when you are done.** An open Studio follows the runs as they happen, so it stays up, and so does a database that sleeps.
- **The values of a run are not kept** under `serve` unless `keepValues` says so ([What the app keeps](studio-api.md#what-the-app-keeps)).
- **A server's Studio does not change workflows.** They reach it [through Git](studio-workflows.md#save-it-and-take-it-to-production).

`blokctl serve --studio` puts Studio in the app's own process and at its address instead. It works, and `studio serve` will replace it.

## Pitfalls

- **Scale to zero stops your workers too.** While no replica runs, no queue job
  or cron runs either; a due cron tick fires when a replica comes back. Keep one
  replica (`min_machines_running = 1`, `minScale: "1"`) when jobs must run on time.
- **Never use SQLite in production.** Replicas cannot share it, and these
  platforms throw a container's disk away on redeploy. Use Postgres.
- **On AWS Lambda a database is required**, not only recommended: a function's disk
  is read-only, so `serve` without `DATABASE_URL` stops at boot. The template asks for it.
  Crons and queues do not run there: Lambda freezes the process between requests.
- **Do not put secrets in `blok.json`, the Dockerfile or `env`.** Use the
  platform's secrets for `BLOK_JWT_SECRET`/`DATABASE_URL`, and connections for
  node credentials.
- **A host that freezes an idle app instead of stopping it** (gVisor
  `checkpoint`, a microVM snapshot) should ask first: set `BLOK_FREEZE_TOKEN` and call
  `POST /__blok/freeze` with it as the bearer token. `200` means nothing is under way
  and every database connection is closed; `409` means not now. After a restore the
  first request is served on new connections
  ([ADR 0057](../architecture/adr-0057-frozen-and-restored.md)).
- **The history Studio shows takes disk.** `serve --workers` deletes finished runs after 30 days, and the
  history of plain runs that succeeded after 7. A small database can keep less: `"retention": { "age": "7d", "traces": "1d" }`
  in `blok.json` (or `BLOK_RETENTION_AGE` and `BLOK_TRACE_RETENTION_AGE`), and
  `BLOK_TRACE_RUNS_PER_SECOND=20` keeps the history of fewer plain runs ([observability](observability.md)).
- **Migrations run at boot.** A migration that fails stops the new version from
  starting; a rolling deploy then keeps the old one serving. Never edit an
  applied migration.
- **Pin the base image.** The Dockerfile uses `ghcr.io/well-prado/blokctl:<version>`
  of the `blokctl` that wrote it; `blokctl upgrade` moves it (see
  [versioning](../releases/versioning.md)).

## Reference

- [ADR 0018: serverless HTTP lifecycle](../history/architecture/adr-0018-serverless-http-lifecycle.md),
  [ADR 0029: migrations and retention](../architecture/adr-0029-app-migrations-and-retention.md),
  [ADR 0030: JWT](../architecture/adr-0030-jwt-for-a-payment-gateway.md),
  [ADR 0033: blokctl upgrade](../architecture/adr-0033-blokctl-upgrade.md),
  [ADR 0039: what is a BLOK app](../architecture/adr-0039-what-is-a-blok-app.md)
- [CLI reference](../reference/cli.md), [blok.json reference](../reference/blok-json.md),
  [versioning](../releases/versioning.md)
