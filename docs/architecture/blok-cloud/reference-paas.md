# Dokku, Coolify and Dokploy: the deploy UX, for designing BLOK Cloud

Clones in BLOK Forge (`blok-forge/.blok/clones/{dokku,coolify,dokploy}`), registered as Forge projects and
indexed in TOS (`dokku/dokku` `3ad64cd`, `coollabsio/coolify` `ac60d23`, `Dokploy/dokploy` `6357b5f`), read
2026-12-16. Paths are relative to each clone. Six citations across the reference maps were checked by hand.
**[inferred]** marks a reading that the code does not state.

Licenses:

- Dokku is MIT.
- Coolify is Apache-2.0.
- Dokploy is Apache-2.0 except the `/proprietary` folders (`LICENSE.MD:5-7`).
  - Those folders hold SSO, audit log, forward-auth, license key and whitelabel code.
  - They fall under a source-available license: production use needs a commercial agreement, and copying is forbidden (`LICENSE_PROPRIETARY.md:5-7`).
  - Separately, `TERMS_AND_CONDITIONS.md:10` forbids reselling Dokploy as a service.
  - **Only patterns are taken from Dokploy, never code.**

## Push to deploy

**Dokku** has no job queue: the build runs inside the SSH session that receives the `git push`.

- Entry: the pre-receive hook calls `dokku git-hook` (`plugins/git/functions:213-232`, `functions:74`), under a lock (`functions:162`).
- Builder detection, in order:
  1. A builder chosen by hand wins (`plugins/builder/triggers.go:12-19`).
  2. `project.toml` selects pack.
  3. `nixpacks.toml` or `railpack.json` selects that builder.
  4. A `Dockerfile` is used only when nothing else claims the app.
- Pipeline: `dokku_receive` → `builder-build` → `builder-release` → `scheduler-deploy` (`plugins/common/functions:909-1010`).

**Coolify** admits each deploy in one database transaction:

- Entry: the GitHub App webhook checks the HMAC (`app/Http/Controllers/Webhook/Github.php:431`) and filters by watch paths (`:573-581`).
- `queue_application_deployment` (`bootstrap/helpers/applications.php:29-175`) then, in one transaction:
  - caps deploys per server (`:60-64`);
  - refuses a second deploy of the same commit (`:78-81`);
  - writes an `ApplicationDeploymentQueue` row (`:87`);
  - cancels superseded deploys (`:112`).
- The deploy itself is a Laravel job with `tries=1` and a one-hour timeout (`app/Jobs/ApplicationDeploymentJob.php:140-142`).
- Images are tagged with the commit SHA (`:1874-1876`).

**Dokploy** has the most careful webhook:

- Entry: `apps/dokploy/server/routes/deploy/github.ts` does three checks:
  - verifies each installation's HMAC (`:60-91`);
  - honours `[skip ci]` (`:107-123`);
  - matches apps by branch, repository and `autoDeploy`, with watch paths (`:236-286`).
- The deploy queue lives in memory, one FIFO per group (`server/queues/in-memory-queue.ts:86`), so it is lost on a restart **[inferred]**.
- A deploy hook takes a token (`routes/deploy/refresh-token.ts:38-52`).

## Preview environments per pull request

- **Coolify:**
  - A `pull_request` webhook dispatches `ProcessGithubPullRequestWebhook` (`Github.php:594-620`). Fork PRs deploy only when public previews are on (`app/Jobs/ProcessGithubPullRequestWebhook.php:117-122`).
  - URL template `{{pr_id}}.{{domain}}`, with `{{random}}` also available (`app/Models/ApplicationPreview.php:427-435`). Without a domain it falls back to sslip (`:232-238`).
  - Preview variables are separate `is_preview` rows, seeded from production (`app/Models/EnvironmentVariable.php:155-183`). A fork PR never receives a value still equal to production's (`ApplicationDeploymentJob.php:3259-3272`).
  - On close, `CleanupPreviewDeployment` stops and deletes the preview (`app/Actions/Application/CleanupPreviewDeployment.php:30-60`).
- **Dokploy:**
  - Previews are gated by labels and by the author's collaborator permission (`apps/dokploy/src/utils/preview-deployment.ts:23-80`).
  - A lock per app and PR (`github.ts:33-43,475`) and a limit per app, 3 by default (`:494-499`).
  - Preview variables are their own set (`previewEnv`); production is not copied. `DOKPLOY_DEPLOY_URL` is injected (`packages/server/src/services/application.ts:419-421`).
  - A PR comment is updated as the preview moves from running to success or error (`services/preview-deployment.ts:213-225`).
  - Previews have an `expiresAt` column (`db/schema/preview-deployments.ts:39`).
- **Dokku** has no previews in core (`docs/deployment/application-management.md:194-197`, `apps:clone`).

## Zero downtime and rollback

- **Dokku:**
  - Each new container must pass `check-deploy`; a failure kills the new container and leaves the old ones serving (`plugins/scheduler-docker-local/bin/scheduler-deploy-process-container:83-108`).
  - Old containers retire after `wait-to-retire`, 60 s by default (`docs/deployment/zero-downtime-deploys.md:116`).
- **Coolify:**
  - `rolling_update` starts the new container and polls its health, with a bounded wait (`ApplicationDeploymentJob.php:3562-3780`). It then waits a drain period and stops the old one.
  - A disabled health check counts as healthy (`:3695-3698`), which is the trap.
  - Rollback re-queues an old commit with `rollback: true` and skips the build when the image exists (`app/Livewire/Project/Application/Rollback.php:51-68`, `ApplicationDeploymentJob.php:1928`). It keeps 2 images by default.
- **Dokploy:**
  - Swarm updates run start-first with `FailureAction: rollback` (`packages/server/src/utils/docker/utils.ts:741-749`).
  - After the update, `waitForSwarmServiceUpdate` fails the deploy if Swarm rolled back or paused (`utils/docker/swarm-update.ts:131-189`), so "done" means really rolled forward.
  - Versions are kept as `<app>:v<N>` with a JSON snapshot of the deploy context (`services/rollbacks.ts:66-89`). That snapshot includes registry credentials, which is the trap. Rollback is off by default (`db/schema/application.ts:130`).

## Domains, databases, logs

- **Automatic hostnames:**
  - Coolify: `<uuid>.<ip>.sslip.io` or a wildcard domain per server (`bootstrap/helpers/shared.php:1692-1736`).
  - Dokploy: `<name>-<hash>-<ip>.sslip.io` (`templates/index.ts:33-45`).
  - Dokku: `<app>.<global vhost>` (`plugins/domains/functions:307-320`).
- **DNS checks:**
  - Coolify compares A/AAAA records with the server IP (`app/Actions/Shared/CheckDomainDns.php:20-75`) and can create Cloudflare records (`app/Jobs/ConfigureDnsRecordJob.php:45-62`).
  - Dokploy only warns on a mismatch (`services/domain.ts:179-242`).
- **Databases:**
  - Dokku's `datastore:link` sets `DATABASE_URL` and restarts the app (`docs/advanced-usage/datastore-management.md:64`).
  - Coolify and Dokploy only show the URL. The user references `{{environment.KEY}}` or `${{project.X}}` (`bootstrap/helpers/constants.php:168`, `utils/docker/utils.ts:472-530`).
- **Logs:**
  - Coolify appends JSON entries with `hidden` and `sensitive` flags to one column (`app/Models/ApplicationDeploymentQueue.php:359-415`); its UI polls every 2 s.
  - Dokploy tails a log file over a WebSocket (`apps/dokploy/server/wss/listen-deployment.ts:40-160`).
  - Dokku tees each build to `data/builds/<app>/<id>.log` (`plugins/common/functions:1219-1233`).

## Data model (Coolify and Dokploy)

| Concept | Coolify (`database/schema/testing-schema.sql`) | Dokploy (`packages/server/src/db/schema/`) |
|---|---|---|
| App | `applications` `:118`: `fqdn` as a comma-separated string, git repository, branch and commit, `build_pack`, `health_check_*`, `preview_url_template` | `application.ts:91-240`: `env`, `previewEnv`, `buildType`, `autoDeploy`, `watchPaths`, `rollbackActive` |
| Environment | `environments` `:314` | `environment.ts:16-31`, `isDefault` |
| Deploy | `application_deployment_queues` `:30`: `commit`, `status`, `logs`, `rollback`, `pull_request_id` | `deployment.ts:20-73`: `status`, `logPath`, `previewDeploymentId`, `rollbackId` |
| Preview | `application_previews` `:60`: `pull_request_id`, `pull_request_issue_comment_id`, `fqdn` | `preview-deployments.ts:12-39`: `branch`, `pullRequest*`, `expiresAt` |
| Domain | inside `applications.fqdn` | `domain.ts:26-59`: `host`, `https`, `certificateType`, `previewDeploymentId` |
| Variables | `environment_variables` `:293`: `is_preview`, `is_buildtime`, `is_shared` | columns of `application`, encrypted (`application.ts:102`) |

## What BLOK Cloud takes

1. **Deploy admission in one transaction (Coolify).** It refuses a commit that is already queued, cancels superseded deploys and caps concurrency. The deploy itself becomes a BLOK durable workflow keyed by the app, not a one-shot job.
2. **The deploy row is the source of truth.** Commit, image digest, status, rollback flag and finish time. Each row maps to one Azure Container Apps revision.
3. **Webhook hygiene (Dokploy).** HMAC per installation, `[skip ci]`, watch paths, a lock per PR, and a deploy hook token for CI.
4. **Cutover gated by health, with a bounded wait.** Wait on `/ready`, which every BLOK app has, so health is never optional. Then move traffic, keep the old revision for a drain period, and deactivate it.
5. **Confirm the platform rolled forward (Dokploy)** before marking a deploy done.
6. **Rollback redeploys an immutable digest plus a config snapshot,** keeping N. Secrets stay out of the snapshot.
7. **Preview UX.** The `{{pr_id}}.{{domain}}` template, a PR comment that changes with the preview's state, a limit per app, expiry, and a mirror to GitHub Deployments.
8. **Preview secrets.** Separate from production; fork PRs never see production values. A `BLOK_DEPLOY_URL` variable is injected.
9. **Attaching Postgres writes `DATABASE_URL` and restarts (Dokku).** `blokctl serve` already runs migrations at boot.
10. **Deploy logs as an append-only stream with a `sensitive` flag,** tailed live in Studio and with `blokctl cloud logs -f`.

Avoid:

- an in-memory deploy queue, or jobs that run once with no retry;
- credentials inside rollback snapshots;
- opt-in health checks;
- domains stored in one string column;
- logs rewritten in one JSON column under a row lock.
