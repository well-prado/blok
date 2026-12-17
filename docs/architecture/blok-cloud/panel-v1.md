# BLOK Cloud panel v1: the control plane on Azure Container Apps

- Status: working, 2026-12-17. This is phase C of [azure.md](azure.md) §6, cut to what makes the panel ready for a real app. §8 has the acceptance results. Since 2026-12-17 the control plane runs on Azure at https://ca-blokcloud-control.orangesand-eef73467.centralus.azurecontainerapps.io (`cd cloud && bun scripts/host.ts` ships the committed `cloud/`); `bun scripts/local.ts` runs the same one on the operator's machine, against the same database, for when the hosted one is down. Never run both: each would run the clock.
- The user's bar: "it has to be ready, and as simple as Vercel to get the app up fast." The first real tenant is the Hybrid Pay gateway (`well-prado/HybridPay`, app in `gateway/`), which moves off its VPS.
- The design is the Claude Design canvas `EzGhmy6BRhAaNXpAtSBv2K`, with 4 screens: Projects, New project (one page), First deploy, and Project with Overview / Deployments / Logs / Settings. §4 lists the data each screen needs.

## 1. What "ready" means

These are the acceptance tests, run against Azure, with nothing done by hand between steps.

1. **Sign in.** The first visit creates the owner account; signup closes after that.
2. **Connect GitHub.** One click creates the GitHub App through GitHub's manifest flow, and a second click installs it on the repositories.
3. **Create a project.** Pick a repository, branch and root directory (`gateway/` for Hybrid Pay). The panel detects `blok.json`, the runtimes, the workflows by trigger, the migrations, the `env` names and the connections that need secrets. Choose a plan (Hibernate or Always-on), fill the variables and connections, and press Deploy.
4. **The first deploy goes live** with a URL, phases (build, start, live) and a live build log, in under 5 minutes for the gateway.
5. **A push to the branch deploys by itself** (GitHub webhook).
6. **Rollback in one click** goes back to an earlier deploy (the image and the variables it had). Undo is a rollback to the deploy you left.
7. **Runtime logs** follow live, filterable by text and level.
8. **Custom domain** (Always-on only): add a host, and the panel shows the CNAME and TXT records, verifies them, issues the managed certificate and binds it.
9. **Settings edits are staged** and go live with the next deploy (a Deploy button applies them).
10. **Hibernate apps are woken by the clock** for due runs and cron fire times (azure.md §4.2).

**Acceptance apps:**
- **The gateway** at its current `main`, on Always-on, with the fake Asaas (`fake-asaas/`) and test connection values, deployed by GitHub push: every migration applies (42 at main on 2026-12-17), `/ready` answers 200, the minute crons write, and rollback and the domain flow work. It is deleted afterwards. The real move is the user's.
- **A `blokctl init` app** on Hibernate, woken by the clock for a due `wait`.

## 2. Architecture

- **`cloud/` is a BLOK 3 app in this repository** (ADR 0021). It uses the ejected `@blok/auth` (first-run signup only), its own migrations (`cloud_*` tables), and HTTP workflows under `/v1` with `auth: required`.
- **Nodes are TypeScript on Bun.** ADR 0021 asks for Rust nodes, but the Rust worker still allows only `std` and `serde_json` (ADR 0019); the control plane needs HTTPS, RS256 signing and a Postgres admin client. Bun has `fetch`, WebCrypto and `Bun.sql` built in, so v1 adds no npm dependency to the nodes. The nodes move to Rust when the crate slice lands.
  - The provider code lives in plain modules, `cloud/lib/azure/*.ts` and `cloud/lib/github/*.ts`, imported by thin nodes. The modules are unit-tested with `bun test`, with `fetch` mocked.
- **The panel** is a React 19 + Vite + Tailwind 4 + shadcn/ui SPA in `cloud/panel/`. It builds into `cloud/public/`, which `serve` already serves as a SPA fallback (`index.html`).
- **Where it runs:** the control plane deploys like any app (the `deploy init` image). It runs on the standard environment, Always-on, min 1, with the user-assigned identity `id-blokcloud-control`. Its state lives in the database `blokcloud_control` on the private Postgres (§5).
- **Azure access** is ARM REST through `fetch`. The token comes from one of two places:
  - **In Azure,** the managed identity endpoint (`IDENTITY_ENDPOINT` + `IDENTITY_HEADER`, `client_id` of `id-blokcloud-control`).
  - **Locally,** `az account get-access-token --resource https://management.azure.com/`.
  The connection `azure` says which to use: `{ "mode": "identity" | "cli", "subscription": ..., "client_id": ... }`.
- **Secrets at rest** (connection fields, secret variables, database passwords, the GitHub App key and its webhook secret) are AES-256-GCM sealed with a root key from the connection `root-key`. They are never returned by the API. The journal never holds a secret value: steps pass ids, and the node that needs the value unseals it.
- **Build path** (no Docker anywhere in the control plane):
  1. Download the commit's tarball from GitHub with an installation token.
  2. Extract it and take `root_dir` as the context.
  3. If there is no Dockerfile, run `blokctl deploy init --target cloudrun --base-image <base>` there. The control plane runs in the `blokctl` image, so the binary is present.
  4. Tar the context, upload it to ACR (`listBuildSourceUploadUrl`), and `scheduleRun` a `DockerBuildRequest` for `apps/<project>:d<n>`.
  5. Poll the run, then read the digest and the log link (`listLogSasUrl`).
- **Publishing a deploy:**
  1. One ARM PUT of the container app body, the same shape as `crates/blok-cli/src/commands/cloud.rs`:
     - secrets `db-url`, `jwt`, `connections` (`BLOK_CONNECTIONS_JSON`) and `acr-pull`;
     - the variables;
     - readiness on `/ready` (threshold ≤ 48), liveness on `/health`;
     - `BLOK_DB_POOL_MAX=4`;
     - min 0 (Hibernate, Express environment) or 1 (Always-on, standard environment, `Multiple` revision mode with the revision suffix `d<n>`).
  2. Wait for `Succeeded`, then for `/ready`.
  3. On standard, send 100 % of traffic to the new revision and deactivate the previous one (azure.md §8).
- **Rollback:**
  - **Standard:** reactivate the old revision and move the traffic to it.
  - **Express:** PUT the old image digest with that deploy's variables.
  In both cases the rollback creates a new deploy row of kind `rollback`. Migrations are never reversed.

## 3. Tables (migrations in `cloud/migrations/`)

| Table | Columns |
|---|---|
| `cloud_projects` | id, name, slug (unique; the container app is `ca-<slug>`), repo (`owner/name`), installation_id, branch, root_dir, tier (`hibernate`/`always_on`), region, url, status (`deploying`, `running`, `asleep`, `failed`), current_deploy_id, pending_json (staged settings), created_at |
| `cloud_deploys` | id, project_id, n (per project, from 1), kind (`push`, `manual`, `cli`, `rollback`), sha, message, branch, status (`queued`, `building`, `starting`, `live`, `failed`, `superseded`), failed_step, phases_json, image, image_digest, revision, settings_json (the variables and connection versions used, without values), acr_run_id, log_link, created_at, finished_at, run_id |
| `cloud_env` | project_id, key, kind (`variable`, `public`, `secret`), value_sealed, version |
| `cloud_connections` | project_id, name, fields_sealed, version |
| `cloud_domains` | project_id, host, status (`pending_dns`, `verifying`, `issuing`, `active`, `failed`), cname_target, txt_name, txt_value, cert_id, error, created_at |
| `cloud_databases` | project_id, server, db_name, role, password_sealed |
| `cloud_github` | id = 1, app_id, slug, client_id, private_key_sealed, webhook_secret_sealed, created_at |
| `cloud_wakes` | project_id, at, kind (`cron`, `run`), target, reason, woke_at |
| `cloud_audit` | id, at, actor, action, object, data_json; append-only, the app role gets INSERT and SELECT only |

The users table is `@blok/auth`'s. v1 has one team, the owner; teams come later.

## 4. HTTP surface

The panel's data needs, from the design hand-over, with paths under `/v1`:

| Screen | Calls |
|---|---|
| Projects | `GET /v1/projects` (name, status, plan, region, url, kind, last deploy, `next_wake_at` or replicas); `GET /v1/usage/summary` |
| New project | `GET /v1/github/status` (app connected, install URL); `GET /v1/github/repos`; `POST /v1/detect {repo, ref, root_dir}`; `GET /v1/regions`; `POST /v1/projects {name, repo, branch, root_dir, plan, region, env[], connections{}}` returns `{project_id, deploy_id}` |
| GitHub | `GET /v1/github/manifest` (the form the panel posts to GitHub); GitHub returns to the panel page `/github/created?code&state`, which calls `POST /v1/github/convert {code, state}` and then opens the install URL; `POST /v1/github/webhook` (public, rate-limited; see below). Without an App, a `github-token` connection lists repositories and reads tarballs |
| First deploy | `GET /v1/deploys/:id` (n, sha, branch, phases[{name, status, started_at, finished_at}], url, timings); `GET /v1/deploys/:id/logs?after=` (build log, polled every 2 s) |
| Overview | `GET /v1/projects/:id`; `GET /v1/projects/:id/usage`; `GET /v1/projects/:id/wakes?limit=3` |
| Deployments | `GET /v1/projects/:id/deploys`; `POST /v1/projects/:id/deploys {apply_pending}`; `POST /v1/projects/:id/rollback {deploy_n}` |
| Logs | `GET /v1/projects/:id/logs?q&level&after=` (runtime log stream, polled) |
| Settings | `GET /v1/projects/:id/settings`; `PATCH /v1/projects/:id/pending`; `DELETE /v1/projects/:id/pending`; `POST /v1/projects/:id/domains {host}`; `POST /v1/projects/:id/domains/:host/verify`; `DELETE /v1/projects/:id/domains/:host`; `DELETE /v1/projects/:id {confirm_name}` |
| CLI | `blokctl cloud deploy` keeps working on its own (v0). It moves onto this API later. |

**The webhook trusts nothing it is sent.** A workflow sees the parsed body, not the raw bytes, so `X-Hub-Signature-256` cannot be checked. The push event is therefore only a nudge:
1. The control plane takes `repository.full_name` and `ref` from it.
2. For each project on that repository and branch, it reads the branch head from GitHub with its own installation token.
3. It deploys only if the head differs from the last deployed sha.

A forged call can, at most, cause one extra read of GitHub. Checking the signature becomes possible once `serve` exposes the raw body to a workflow, which is a separate gap.

Auth uses `POST /auth/login` and `POST /auth/refresh` from `@blok/auth` (15-minute access token, single-use refresh token, 30-day session). Every `/v1` route requires auth except the webhook. `convert` checks and spends a `state` that the manifest step stored. A route no workflow serves answers a JSON 404; only a browser navigation gets the panel page.

## 5. Infrastructure added in v1

- **`psql-blokcloud-prv-centralus`** (B2s): public network access off, a private endpoint in a new subnet `snet-pe` of the VNet, and the private DNS zone `privatelink.postgres.database.azure.com` linked to it. It holds Always-on apps (the gateway's PII and payments) and the control plane's own database.
- **The current public server stays** for Hibernate apps, because the Express environment has no VNet.
- **The managed identity `id-blokcloud-control`** (principal `6160c95f-27e1-4533-88ec-fe35e2bae82c`) is Contributor on the three `blokcloud-*` groups since 2026-12-17, and nowhere else. The operator's account was given Role Based Access Control Administrator on the subscription by its Owner to grant it; use that role only on the `blokcloud-*` groups.
- **The control plane, `ca-blokcloud-control`** (https://ca-blokcloud-control.orangesand-eef73467.centralus.azurecontainerapps.io), is made by `cloud/scripts/host.ts`:
  1. It packs the committed `cloud/` (HEAD, without `panel/` and `tests/`), runs `deploy init` with the pinned base image, and builds `apps/blokcloud-control:<sha>` in ACR Tasks.
  2. It puts the app with a tenant's body (`buildAppBody`), then changes it: the identity is attached and pulls the image (no registry password), one revision (`Single`), exactly one replica (two would both run the clock and the queues), and a pool of 10 connections.
  3. Its secrets are the ones `local.ts` keeps in `~/.blokcloud/control-plane/` (root key, JWT, database password), and its connections are `root-key`, `azure` (`mode: identity` with the identity's client id), `pg-public` and `pg-private`. There is no `github-token`: the operator's personal token does not go to a subscription other people can read, so repositories are reached through the GitHub App, which is created from the hosted panel.
  4. It reaches the private Postgres through the VNet, and the public one through its `allow-azure-services` rule, so the operator IP rule `operator-local` is needed only while `local.ts` runs (it adds the rule again on start).
  5. The slug `blokcloud-control` is reserved: no project can take the app's name.
- **Login is rate-limited per IP** (10 a minute for `/auth/login`, 30 for `/auth/refresh`, 10 for `/auth/signup`). Behind the Container Apps proxy the caller is the last `X-Forwarded-For` entry; a burst of 15 at once got 429 past the allowance.

## 6. Not in v1

Each of these is named in the design or in azure.md, and each is cut on purpose:
- previews per pull request;
- frontend builds (Inertia, SSR);
- teams and more than one user;
- the per-day usage chart (v1 shows an estimate);
- the edge for custom domains on Hibernate apps;
- hosts as a provider;
- moving the CLI onto the API.

## 7. How it is built

The work is split into blocks, each of which owns its files, built in parallel worktrees and merged into `cloud-panel-v1` when green:

| Block | Owns | Done when |
|---|---|---|
| A. App core | `cloud/blok.json`, `cloud/migrations/`, `cloud/blocks/`, `cloud/nodes/v1/core/`, `cloud/workflows/v1/{projects,settings,deploys-read,auth}/`, `cloud/lib/seal.ts`, `cloud/tests/core/` | `blokctl check` passes; signup only on first run; the projects, settings and read-only deploys API answer under `blokctl dev`, with secrets sealed and never returned |
| B. Azure provider | `cloud/lib/azure/`, `cloud/tests/azure/` | ARM client with the two token sources; ACR upload, `scheduleRun`, run status, log link and pull tokens; ACA app PUT/GET, revisions, traffic, deactivate and log-stream token; managed certificates and custom domains. Unit tests pass, and a live smoke (opt-in) builds and runs a test app |
| C. Panel | `cloud/panel/`, `cloud/public/` | The 4 screens of the design against §4, a mock mode for development, `bun run build` writes `cloud/public/` |
| D. GitHub | `cloud/lib/github/`, `cloud/lib/detect.ts`, `cloud/tests/github/` | Manifest and conversion, app JWT, installation token, repositories, tarball, file at a ref, webhook HMAC, and detection of a BLOK project (root dir, runtimes, triggers, migrations, env, connections) |
| E. Wiring | `cloud/nodes/v1/{build,publish,clock,domains,logs,github}/`, `cloud/workflows/v1/{deploys,github,clock,domains,logs}/` | The deploy, rollback, push, domain, log and clock workflows, and the acceptance tests of §1 |

## 8. Acceptance results (2026-12-17)

The control plane ran locally under `serve --workers`; the apps ran on Azure. Everything below was deleted afterwards through `DELETE /v1/projects/:id`, which tears down the container app, the ACR repository and pull token, and the tenant database and role.

| Test | Result |
|---|---|
| Gateway (`well-prado/HybridPay`, `gateway/`, Always-on, private Postgres, 12 fake connections) | queued to live in 153 s (source 10.8 s, ACR build 58.7 s, database 3.7 s, release 23.5 s, ready 55.7 s); all 42 migrations applied; `/ready` 200 |
| Redeploy with a changed variable | 147 s; the new revision carries the new value |
| Rollback to the earlier deploy | 59 s (no build; reactivates the old revision); back to the old value |
| Runtime and build logs | runtime lines in about 1.8 s, polled with a cursor; the build log streams while ACR builds |
| Hibernate app (`gateway/tests/fixtures/sweep-app`) | built and live; the control plane killed twice during the ready step resumed from its journal without rebuilding; scaled to zero after about 12 min; a queued job made the clock wake it within one tick (job done 10.3 s after it was queued) |
| Push nudge | a push of the live head deploys nothing; a changed head queues one push deploy (simulated by changing the stored sha, not by pushing); a second nudge meanwhile is skipped |
| Through the panel, on Postgres | signup, repositories from the `gh` token, detect (`gateway/`: 192 workflows, 42 migrations, 12 connections; the root picker switches to `sweep-app`), Hibernate deploy live in 1:52 (build 1:02, start 43.9 s) with the build log streaming, project overview, runtime logs; a secret variable staged in Settings reached the app as a Container Apps secret, and the run journal held only its envelope; "Deploy changes" live in 2:26 on the new base image, with whole log lines; delete from Settings in about 71 s, leaving nothing on Azure |

**Not tested on Azure:** creating a GitHub App (it needs a public URL), commit statuses (they go through the App), custom domains (no test domain; unit tests only) and the cron wake of a Hibernate app (it shows in the plan, but its fire time was hours away).

**Found by the runs and fixed:** the build context dropped every folder named `target`, not only the top one; a Hibernate deploy never reports a ready revision name, so readiness is the healthy revision on the new image; a long step that held its transaction made SQLite lose the run's lease, so steps that call Azure, GitHub or Postgres now only read and a short step records the answer; a second app delete hit Azure's lock conflict; an unknown API route answered the panel's HTML; `serve` wrote each log line in pieces.
