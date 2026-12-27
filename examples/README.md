# Examples

Three complete BLOK 3 apps. Each starts with one command, on Docker alone, and CI starts them the
same way on every change to the core (`.github/workflows/examples.yml`).

| App | What it shows |
|---|---|
| [`taskhub`](taskhub) | A JSON API: sign-up and login, projects and their tasks with CRUD, each user seeing only their own, on Postgres. No custom node but the auth block's |
| [`saas-pilot`](saas-pilot) | A SaaS: a React page app over auth, teams, billing, mail, notifications, a job queue, outgoing webhooks and file storage |
| [`polyglot-chain`](polyglot-chain) | One workflow whose ten steps are written in ten languages |

[`every-form`](every-form) is smaller, needs only `blokctl`, and has every trigger, every form of workflow and every state of a run: Studio is tested on it.

## Run one

```bash
cd examples/taskhub
docker compose up --build --wait    # Postgres and the app, on http://localhost:8080
docker compose down -v              # stop it and drop its data
```

`PORT=9000 docker compose up ..` uses another port. The first build of `polyglot-chain` downloads
eight compilers and takes several minutes.

With `blokctl` installed ([how](../README.md)) you can also work on an app without Docker, on SQLite,
with reload on save and Studio at `/__blok`:

```bash
cd examples/taskhub && blokctl dev
```

## Try them

**taskhub**

```bash
base=http://localhost:8080
token=$(curl -s $base/auth/signup -H 'content-type: application/json' \
  -d '{"email":"ana@example.com","password":"a long passphrase"}' | jq -r .token)
project=$(curl -s $base/projects -H "authorization: Bearer $token" -H 'content-type: application/json' \
  -d '{"name":"Launch"}' | jq -r .id)
curl -s $base/tasks -H "authorization: Bearer $token" -H 'content-type: application/json' \
  -d "{\"project_id\":\"$project\",\"title\":\"Write the announcement\"}"
curl -s "$base/tasks?project_id=$project" -H "authorization: Bearer $token"
```

**saas-pilot**: open <http://localhost:8080> and sign up. Mail, storage and billing need the
credentials of their providers (`blokctl connection add --help`).

**polyglot-chain**

```bash
curl -s http://localhost:8080/checkout -H 'content-type: application/json' -d '{
  "customer": "ana silva", "state": "SP",
  "lines": [{ "name": "Coffee", "quantity": 2, "unitCents": 1990 }]
}' | jq -r .text
```

## Start your own

`taskhub` and `saas-pilot` began as blueprints, so your own app starts the same way:
`blokctl new my-app --blueprint api` (or `saas`). `blokctl blueprints list` shows the others.
