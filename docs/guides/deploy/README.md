# Deploying a BLOK app

A BLOK app runs anywhere as one command, `blokctl serve`, in the `blokctl` image: production HTTP,
JWT auth, `/health` and `/ready`, migrations applied at boot, a graceful drain on `SIGTERM`. The
[example](example/) is a one-route app; its test generates every target's files and checks that
BLOK Cloud accepts it.

## What `serve` needs

| Setting | What |
| --- | --- |
| `--db postgres://...` or `DATABASE_URL` | The project database (SQLite only for a single replica) |
| `PORT` or `--port` | The HTTP port |
| `BLOK_JWT_SECRET` (+ `BLOK_JWT_PREVIOUS_SECRETS`), or `BLOK_JWT_JWKS_URL` | How `auth: required` routes check tokens ([ADR 0030](../../architecture/adr-0030-jwt-for-a-payment-gateway.md)) |
| `--workers` | Also run queued jobs, crons, retries and retention on this replica |
| `BLOK_DB_POOL_MAX` | Each of its two Postgres pools (default 10) |
| Connections | Your secrets, sealed per environment (`blokctl connection add`, or BLOK Cloud's `.blok/connections.cloud.secret.json`) |

Run `blokctl check`, `blokctl doctor` and `blokctl test` before every deploy, and `blokctl build`
to compile Go, Rust, Java, Kotlin, C#, Swift or Dart workers ahead of time.

## BLOK Cloud

```bash
blokctl cloud verify                 # is this folder a BLOK app BLOK Cloud deploys? (ADR 0039)
blokctl cloud login --url https://<panel>
blokctl cloud deploy --tier hibernate          # or always-on
blokctl cloud logs -f
blokctl cloud run <app> -- blokctl migrate status
blokctl cloud domains add api.example.com      # always-on only
```

`deploy` uploads the git-tracked files (never `.blok/*.secret.json` or `.env*`); the panel builds,
releases and lists the app. A folder in a GitHub checkout deploys on every push to its default
branch. In CI, set `BLOK_CLOUD_TOKEN` and `BLOK_CLOUD_URL` instead of logging in.

## Your own platform: `blokctl deploy init`

```bash
blokctl deploy init --target fly          # Dockerfile, .dockerignore, fly.toml
blokctl deploy init --target cloudrun     # Cloud Run service
blokctl deploy init --target keda         # Kubernetes + KEDA scale-to-zero manifests
blokctl deploy init --target aws-lambda   # Lambda (container image)
```

Each writes a multi-stage Dockerfile `FROM` the `blokctl` image of the app's release, with the
polyglot workers prebuilt per language, ending in `blokctl serve`, plus the platform's manifests,
and prints the next commands (the secrets to set, the deploy). `blokctl upgrade` keeps these files
on the newest release, merged with your edits.

```bash
cd docs/guides/deploy/example
blokctl check && blokctl deploy init --target fly
docker build -t guide-deploy . && docker run -p 8080:8080 -e PORT=8080 guide-deploy
curl 'localhost:8080/hello?name=Ada'
```

## Checklist

- Postgres in production; one `--workers` replica at least when the app has queues, crons or
  durable runs (more are safe: runs are leased and every write is fenced).
- `/health` for liveness, `/ready` for readiness: never bind a workflow there.
- Observability: see [observability](../observability/README.md).
- A project of services (`"services"` in the root `blok.json`, ADR 0038) deploys as one app per
  service; only `"public"` ones get a URL.
