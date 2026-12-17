# BLOK Cloud on Azure: a Vercel-easy deploy for BLOK 3 apps

- Status: proposal, 2026-12-16. Phase A (the proof by hand) ran the same day in `centralus`; its results are in §8. The decisions in §7 are the user's.
- Goal, in the user's words: deploy BLOK 3 apps "as easy as possible", serverless, the way Vercel and Laravel Cloud do, on Deskree's Azure subscription, kept "as separated as possible" from Deskree's projects there.
- Sources:
  - the Azure subscription, read with `az`, read-only;
  - the code of this repository;
  - four source maps in this folder: [reference-paas.md](reference-paas.md) (Dokku, Coolify, Dokploy), [reference-serverless.md](reference-serverless.md) (Knative, KEDA HTTP add-on, kamal-proxy) and [reference-nitric-azure.md](reference-nitric-azure.md) (Nitric's Azure provider), plus the earlier [reference-ubicloud.md](reference-ubicloud.md) and [reference-omicron.md](reference-omicron.md);
  - web research on Azure, Laravel Cloud and Vercel, with source dates in the text.
- The seven new repositories are cloned in BLOK Forge (`blok-forge/.blok/clones/`), registered as Forge projects and indexed in TOS, so `recall`, `trace` and `impact` answer over them.

## 1. The Azure subscription as it is (read 2026-12-16)

**Account**
- Tenant "Deskree" (`oby.dev`), one subscription, "Azure subscription 1".
- Our user is **Contributor at subscription scope**:
  - can create, change and delete resources;
  - can register resource providers;
  - **cannot create role assignments, custom roles or resource locks**;
  - has no billing access, so a separate subscription is not ours to make.

**Deskree's resources, which BLOK Cloud never touches:**
- `metafour-rg` (an AKS cluster in eastus2, with its node group `MC_metafour-rg_metafour_eastus2`). Their projects run in this cluster.
- `lobby-relay-rg` (one VM in centralus).
- `NetworkWatcherRG`.

**Policies and providers**
- No Azure Policy assignments and no locks.
- `Microsoft.App`, `ContainerRegistry`, `KeyVault`, `OperationalInsights` and `Network` are registered.
- `Microsoft.DBforPostgreSQL` was not registered. The user approved registering it for phase A (subscription-wide, harmless to other resources).
- **Postgres Flexible is restricted for this subscription's offer in `eastus2`, `eastus`, `southcentralus` and `westus2`** ("location is restricted"). `centralus` accepts it, so BLOK Cloud runs there.

**Container Apps quota, per region** (brazilsouth and eastus2 alike, none used):

| Quota | Limit |
|---|---|
| Managed environments | 20 |
| Express environments | 350 |
| Sandbox cores | 200 |

The provider also offers `builders` (source to image, preview), `sandboxGroups` and `sessionPools`.

## 2. How the reference platforms make it easy

**Laravel Cloud** ([architecture post, 2025-07-24](https://laravel.com/blog/one-minute-or-less-how-we-built-laravel-clouds-architecture); [scale-to-zero post, 2026-06-15](https://laravel.com/blog/how-we-built-laravel-clouds-scale-to-zero))
- Runs on AWS EKS behind Cloudflare.
- The deploy flow: an SQS FIFO job feeds a Go operator, which builds the image, pushes it to ECR and applies a Deployment.
- Hibernation is a CRIU checkpoint and restore (zeropod) on their own nodes. It wakes in under 500 ms.
- **An always-on scheduler outside the app wakes it for cron.** Queued jobs do not wake it.
- Previews are per PR: each gets its own database, starts with no environment variables (since 2026-07), gets a URL in a PR comment, and is deleted on merge.
- Rollback reuses the previous image.

**Vercel** ([generated URLs](https://vercel.com/docs/deployments/generated-urls), [instant rollback](https://vercel.com/docs/instant-rollback))
- Every deploy is immutable with its own URL, and every branch has a URL that follows its latest commit.
- Production is a set of domains pointed at one deploy, so rollback re-points them in about a second.

**Coolify and Dokploy** ([reference-paas.md](reference-paas.md))
- Each deploy is admitted in one transaction: the same commit is refused twice and superseded deploys are cancelled.
- Cutover waits for health; rollback redeploys a kept image.
- Previews get a `{{pr_id}}.{{domain}}` URL, a PR comment that tracks state, separate secrets, expiry and teardown on close.

**Knative and KEDA** ([reference-serverless.md](reference-serverless.md))
- Requests are held while an app scales from zero, and a request in flight keeps the app alive.
- Tagged revisions at 0 % traffic serve as preview URLs.
- An app wakes when *any* of its triggers is active. HTTP and a SQL query can both wake it.

**What makes a platform feel easy**, in order of how much a first-time user notices:
1. Connect a repository and get an HTTPS URL in about a minute.
2. Push-to-deploy with live logs.
3. Attaching a database sets `DATABASE_URL`, and migrations run on deploy.
4. Secrets per environment, never copied into previews.
5. Zero-downtime deploys and one-click rollback.
6. Logs.
7. Custom domain with automatic TLS.
8. Cron, queues and durable runs with nothing else to set up.
9. A preview per PR.
10. Scale to zero.

BLOK already has the hard part of items 1, 3 and 8:
- `blokctl deploy init` writes a runtime-aware multi-stage Dockerfile (`crates/blok-cli/src/commands/deploy.rs:58-127`);
- `serve` migrates at boot (ADR 0029), drains on SIGTERM, and answers `/health` and `/ready`;
- durable runs, crons with catch-up and the SQL queue already exist.

## 3. Azure Container Apps: the facts that shape the design

Verified on Microsoft Learn; East US 2 retail prices as of 2026-12-16.

**Standard Consumption environment**
- Prices:
  - $0.000024 per vCPU-second while active;
  - $0.000003 per GiB-second;
  - $0.40 per million requests.
- Free grant: 180k vCPU-s, 360k GiB-s and 2M requests a month. The grant is **per subscription**, so it is shared with Deskree.
- No environment fee unless private endpoints or a planned maintenance window are turned on.
- Scale to zero; any KEDA scaler as a custom rule, `postgresql` included; 30 s polling and 300 s cooldown.
- Revisions with labels and traffic weights.
- Free managed certificates (DigiCert) for custom domains. No managed wildcard certificate.
- Jobs: cron, event and manual.
- **Cold start from zero is about 15–37 s, measured** ([Gillius, 2025-10](https://gillius.org/blog/2025/10/cold-start-azure.html); about 20 s in [Microsoft's own comparison, 2026-06-30](https://techcommunity.microsoft.com/blog/AppsonAzureBlog/azure-container-apps-express-for-shipping-container-apps-fast/4531371)).

**Express environment** ([overview](https://learn.microsoft.com/en-us/azure/container-apps/express-overview), [FAQ, 2026-11-20](https://learn.microsoft.com/azure/container-apps/express-faq))
- GA 2026-09-23. Runs on Sandboxes (microVMs) with prewarmed pools.
- **Cold start about 1.5 s** on the same image that takes 20 s on the standard environment.
- Same prices and grant as standard, no environment fee.
- Supported: health probes, HTTP, CPU and memory scaling, user-assigned identity, VNet egress.
- **Not supported:** custom domains, jobs, custom KEDA scalers, multiple revisions or labels, Dapr, sidecars, Azure Files.

**Registry pull without a role assignment**
- An ACR repository-scoped token with pull-only rights and an expiring password, kept as the app's registry secret.
- The admin user also works but opens the whole registry.
- `--registry-identity` tries to create AcrPull and fails for a Contributor.

**Builds**
- `az acr build` (ACR Tasks) builds our Dockerfile in Azure, at $0.0001 per vCPU-second.
- Microsoft notes task runs are "temporarily paused from Azure free credits": to be checked on this subscription.
- ACA's own `builders` only does buildpacks and needs AcrPush through a managed identity, so it does not fit.

**Postgres Flexible Server**

| Tier | Price | Limits |
|---|---|---|
| B1ms | about $16/month | **35 user connections**, no PgBouncer on Burstable |
| B2s | about $53/month | 414 connections |
| General Purpose D2ds_v5 | about $134/month | Built-in PgBouncer |

Neon is not an option: its Azure regions closed to new projects on 2026-04-07 ([Neon](https://neon.com/docs/import/azure-regions-deprecation)).

## 4. The proposal

### 4.1 Two tiers, both on Azure Container Apps

Laravel Cloud has the same split, Flex and Pro.

| Tier | Where | Scale | URL and domains | For |
|---|---|---|---|---|
| **Hibernate** | Express environment | 0 to N, wakes in about 3 s for a BLOK image (§8; Microsoft quotes 1.5 s) | `<app>` on the environment's default domain; custom domains through an edge later (§4.6) | previews, side projects, most new apps |
| **Always-on** | Standard Consumption environment | 1 to N, KEDA, revisions | Custom domains with free managed certificates | production apps with a domain, steady traffic, many crons |

Every preview is a Hibernate app.

### 4.2 Waking an app: the control plane's clock

Express takes no custom KEDA scaler, so the wake cannot come from a scale rule. It comes from the control plane, which is what Laravel Cloud does for cron. The control plane is the one always-on BLOK app.

1. At deploy it stores the app's cron schedules, read from its workflows. It computes each next fire time with `blok_domain::cron::next_run`, which is pure Rust and needs no change to the core.
2. It polls each app's database. All app databases sit on our own Postgres server, so this is one cheap query per app every 15 s. The query looks for:
   - runs due within a lead window (`blok_runs.next_at_ms`, `status IN ('running','waiting')`);
   - queued `blok_dispatch` jobs;
   - runs still `running`.
3. When a cron fire time or due work comes up, it sends one GET to the app's `/ready`. The replica that starts runs `serve --workers`, which resumes due and orphaned runs; the cron scheduler fires the missed tick once (`crates/blok-triggers/src/cron.rs:124-133`).
4. While a run is `running`, it keeps sending a request inside the idle window. That way the platform never cuts a durable run short for lack of HTTP traffic. If it did, the run would resume anyway, but with steps repeated.

The same clock works on the standard environment and on our own hosts later, so there is one wake mechanism everywhere.

A KEDA `postgresql` rule stays an option for Always-on apps.

### 4.3 What a deploy is

Taken from Coolify, Dokploy and Vercel; detail in [reference-paas.md](reference-paas.md).

1. **Admission.** A push (GitHub App webhook, HMAC per installation, `[skip ci]`, watch paths), or `blokctl cloud deploy`, writes a deploy row in one transaction:
   - a commit already queued is refused;
   - a superseded deploy is cancelled.
   Then a durable run keyed by the app (`run_key = app:<id>`) takes it, so one app never has two deploys at once. A crash resumes it, which neither Coolify's `tries=1` job nor Dokploy's in-memory queue does.
2. **Build.** `blokctl deploy init` writes the Dockerfile in a scratch copy when the project has none. Then `az acr build` pushes `apps/<app>:<sha>` and the run records the digest.
3. **Release.** Update the container app to the digest:
   - environment variables and `BLOK_CONN_<name>__<field>` come from ACA secrets;
   - the readiness probe is `/ready`, so health is never optional.
   Wait until the revision is ready (bounded); only then mark the deploy done.
4. **Rollback.** Redeploy an earlier digest. Always-on apps can instead move traffic back to the previous revision, Vercel-style, in about a second.
5. **Previews.** A PR opens a Hibernate app `pr-<n>-<app>` with:
   - its own empty database and role;
   - its own secrets (production values never reach a fork PR);
   - a PR comment that tracks its state;
   - an expiry.
   Closing or merging the PR deletes the app, its database and its pull token.

### 4.4 Data, secrets, registry

**Postgres**
- One Flexible Server per region, holding one database and one role per app and per preview. The role owns only its database.
- The connection string reaches the app as an ACA secret (`DATABASE_URL`), never a plain variable. That is Nitric's mistake.
- `serve` migrates at boot.
- **Grant per app database:** on Azure the `public` schema belongs to `azure_pg_admin`, so a role that owns its database still cannot create tables. The control plane runs `GRANT CREATE ON SCHEMA public TO <role>` after `CREATE DATABASE <app> OWNER <role>`; without it boot fails with `permission denied for schema public`.
- **Core gap:** `blokctl serve` opens up to 10 read-write and 10 read-only connections per replica (`crates/blok-store-sql/src/store.rs:124,129-140`), and the size cannot be configured. On B1ms (35 connections) that fits one replica, so `BLOK_DB_POOL_MAX` is needed before the second app, and the server moves to B2s when more than a handful of apps run.

**Registry**
- ACR Basic.
- One pull-only repository-scoped token per app, rotated by the control plane. No AcrPull, which a Contributor cannot grant.

**Secrets**
- ACA secrets per app.
- Key Vault only if a node later needs rotation (piece 10 of ADR 0021).

### 4.5 Isolation inside the shared subscription

**Resource groups.** Only BLOK Cloud's own, all tagged `project=blok-cloud`:

| Resource group | Holds |
|---|---|
| `blokcloud-core-<region>-rg` | ACR, Log Analytics, Postgres server, VNet |
| `blokcloud-apps-<region>-rg` | Both environments and every app |

Each environment's infrastructure resource group is also named with the `blokcloud-` prefix.

**The VNet exists from day one.** Nitric attaches its environment to a VNet only when a database appears, and adding one later recreates the environment and every app.

**Permissions**
- *v0: the user's own `az login` token from the CLI*, as `az containerapp up` does. Simple, but that token can reach the whole subscription.
- *v1: one request to a Deskree Owner*, which is also the strongest isolation:
  - a user-assigned managed identity for the control plane, with **Contributor on the `blokcloud-*` resource groups only**, so a bug in BLOK Cloud cannot reach `metafour`;
  - a **CanNotDelete lock** on the core resource group, which holds the Postgres data.

**Never touched:** `metafour-rg`, `MC_*`, `lobby-relay-rg`, `NetworkWatcherRG`. Before every create the control plane checks that the target resource group starts with `blokcloud-`.

**Cost**
- A budget on our resource groups, if the subscription's billing type lets a Contributor see costs (to be tested).
- Our usage counts against the free grant Deskree also uses.

**Providers.** Register only `Microsoft.DBforPostgreSQL`, after asking.

### 4.6 Domains

- **Default URLs:** the environment's domain per app; for previews, `pr-<n>-<app>`.
- **Always-on apps:** custom domains go on the container app with a free managed certificate (CNAME straight at the app, or an A record for an apex).
- **Hibernate apps with a custom domain:** they need an edge in front (Azure Front Door Standard, about $35 a month, or Cloudflare for SaaS as Laravel Cloud uses). That comes in phase D, not v1.
- **Our own wildcard domain (`*.<our-domain>`):** needs a wildcard certificate of our own on the standard environment's DNS suffix. Phase D too.

### 4.7 Where this sits against ADR 0021

ADR 0021 and [plan.md](plan.md) chose rented Linux hosts with `blokctl agent`, `blokctl edge` and WireGuard. They rejected Kubernetes *as something we run*.

Azure Container Apps is a managed runtime: nobody on our side runs a cluster. It removes for now the parts the host path needs before its first deploy:
- the router (phase 1);
- the agent;
- the WireGuard mesh;
- host bootstrap.

The rest of the control plane stays as planned (`cloud/`, apps, releases, deploys, routes, blueprints, durable runs keyed by resource), with one change: placement becomes a **provider**.

| Provider | When | Notes |
|---|---|---|
| `aca` | first | The ARM REST API, `Microsoft.App`, API version 2026-07-01 |
| `hosts` | later | The ADR 0021 path, for cost and control |

The clock (§4.2) and the deploy model (§4.3) serve both providers. If the user accepts this, ADR 0021 gets an amendment, or a new ADR records "BLOK Cloud v1 runs on Azure Container Apps".

### 4.8 Cost of the base

| Item | Monthly |
|---|---|
| ACR Basic | $5 |
| Postgres B1ms | $16 (B2s $53) |
| Control plane (Always-on, 0.25 vCPU, 0.5 GiB) | about $6 idle, up to about $20 active |
| Log Analytics | a few dollars at low volume, or logs off |

Base: **about $30 a month, or about $75 a month with B2s**. Hibernating apps cost nothing while asleep, after the shared free grant.

## 5. Gaps in BLOK itself

| # | Gap | Size | Why |
|---|---|---|---|
| 1 | `BLOK_DB_POOL_MAX` (or a URL parameter) for `serve`'s two pools | S, done (#1116) | 35 connections on B1ms; `serve` reads it (default 10), `cloud deploy` sets 4 |
| 2 | `deploy init --target azure`: a `deploy/azure/containerapp.yaml` (ingress, `/ready` probe, min/max, secrets) | S | the same file `blokctl cloud` would submit; a user without BLOK Cloud can deploy by hand with `az containerapp create --yaml` |
| 3 | A list of an app's cron schedules readable from the deployed project, or the control plane loads its workflows | S | the clock in §4.2 |
| 4 | Confirm that a replica started by a single `/ready` request does its work on boot: resumes due runs, claims queued jobs, fires the missed cron tick | S, test only | the wake contract; the cron part is proven (§8) |
| 5 | **TLS in the Postgres driver.** `sqlx` was built without a TLS feature, so `serve` could not reach any managed Postgres (Azure, Neon, RDS all require TLS) | XS, done | fixed with `tls-rustls` in the root `Cargo.toml`; two new lock edges, no new crate |
| 6 | **Publish the `blokctl` image.** `ghcr.io/.../blokctl:3.0.0-beta.6` was never pushed (the release CI has no Actions quota), so `deploy init`'s Dockerfile cannot build anywhere | S | built in our ACR (13–17 min) from a `git archive` of what `dockerfiles/Dockerfile.blokctl` copies (packing the checkout swept in the agent worktrees and filled the disk); `cloud deploy` and the panel use `crblokcloudcus.azurecr.io/blokctl:3.0.0-beta.6-d3151f3` (2026-12-17); the release should still push it to ghcr |
| 7 | `deploy init --target azure` should write an ARM JSON body, not YAML | — | `az containerapp create --yaml` fails on the current API versions (`could not be converted to System.Boolean`); `az rest --method put` with JSON works. Readiness `failureThreshold` must be 1–48 |

## 6. Phases

- **A. Proof, by hand, about 1–2 days.** Needs the user's OK to create resources.
  - Create the two resource groups, the VNet, ACR, Postgres B1ms, one Express environment and one standard environment.
  - Deploy one example app from this repository with the Dockerfile `deploy init` writes.
  - Measure:
    - cold start on Express and on standard, for a BLOK image;
    - a wake by `/ready` with a due run and a cron;
    - rollback by revision;
    - `az acr build` on this subscription;
    - the cost after a week.
  - Delete what the proof leaves behind, by name.
- **B. `blokctl cloud deploy` v0.** A CLI with the user's token:
  - build (ACR Tasks, or local Docker as a fallback), push;
  - create or update the app and its secrets;
  - create the database and role;
  - `logs -f`.
  This already gives "one command to a live URL".

  **Done in #1116 (2026-12-17):**
  - `blokctl cloud deploy [--tier hibernate|always-on] [--local-docker]` and `blokctl cloud logs -f`;
  - a new app reaches its URL in 130–140 s, and a redeploy takes 119 s, of which the ACR build is 73–82 s.

  **Not covered yet:**
  - the `always-on` tier and `--local-docker` were not run against Azure;
  - connections (`BLOK_CONNECTIONS_JSON`) and `blok.json` `env` values;
  - custom domains;
  - the Postgres firewall, which still admits only the proof operator's IP.
- **C. The control plane** (`cloud/`, a BLOK app on its own Always-on tier). Running on Azure since 2026-12-17 ([panel-v1.md](panel-v1.md) §5).
  - GitHub App, deploy admission, durable deploy runs, previews per PR, the clock, rollback.
  - Studio pages for apps, deploys, previews, domains and logs.
- **D. The edge and our domain.** Front Door or Cloudflare for custom domains on Hibernate apps, and the wildcard domain.

## 7. Decisions for the user

1. **Region:** decided, `centralus`. The user chose `eastus2`, where Postgres Flexible turned out to be restricted for this subscription (§1), then `centralus`.
2. **Tiers:** Hibernate on Express plus Always-on on standard (recommended), or only one of them.
3. **The Owner request to Deskree:** the identity part is done (2026-12-17: Contributor on the three `blokcloud-*` groups). The CanNotDelete lock is not placed yet.
4. **ADR 0021:** add `aca` as the first provider and keep hosts for later (recommended), or replace the host path.
5. **Phase A go-ahead:** given, and run (§8).

## 8. Phase A results (2026-12-16, `centralus`)

**What exists.** Everything carries the tags `project=blok-cloud` and `phase=a-proof`; nothing outside the `blokcloud-*` groups was touched.

| Group | Resources |
|---|---|
| `blokcloud-core-centralus-rg` | VNet `10.80.0.0/16` with `snet-aca-std` (delegated to `Microsoft.App/environments`); Log Analytics (30 days, 0.2 GB/day cap); ACR Basic `crblokcloudcus` (admin user off, one pull-only token per app); Postgres Flexible B1ms, PG 17 |
| `blokcloud-apps-centralus-rg` | standard environment `cae-blokcloud-std-centralus` (workload profiles, Consumption, in the VNet); Express environment `cae-blokcloud-xp-centralus`; apps `ca-azproof-std` and `ca-azproof-xp` |
| `blokcloud-infra-centralus-rg` | managed by the standard environment |

**The test app** was made with `blokctl init` (beta.6, Node.js runtime). It has:
- a `GET /ping` that reports the worker's boot time and version;
- a one-minute cron that writes a row;
- a `POST /delay` that writes a row, waits, and writes another row.

Its Dockerfile came from `deploy init` unchanged, with `--base-image` pointing at our ACR. Each app gets its own database and role, `DATABASE_URL` and `BLOK_JWT_SECRET` as ACA secrets, a `/ready` readiness probe, min 0 and max 2.

**Times.** Requests were made with curl from Brazil, on a new TLS connection each time.

| What | Express | Standard |
|---|---|---|
| Create the environment | 19 s | 2 min 46 s (VNet) |
| `blokctl` image, Rust release from source, ACR Tasks | 13–17 min, once per BLOK release | same |
| App image, `az acr build` | 79–90 s; 136.5 MB compressed | same |
| Create or update the app (PUT until `Succeeded`) | 6–28 s | 17–19 s |
| Request with a replica up | 0.5–0.7 s | 0.5 s |
| **Cold start from zero replicas** (`/ready`) | **3.0–3.3 s** | **31.1–31.8 s** |
| Scale to zero after the last request (default cooldown) | 5.5–10.5 min | 10–14 min |
| **Rollback** | redeploy the previous image tag: serving it in **7 s** | reactivate the revision and send it 100 % of traffic: serving it in **35 s** (cold start included; the traffic call alone took 16 s) |

**The wake contract** (gap 4) holds.
- **A run that falls due while the app sleeps.** A 25-minute `wait` fell due with 0 replicas. A mini clock (`select count(*) from blok_runs where status in ('waiting','running') and next_at_ms <= now`, every 15 s, then one `GET /ready`) woke the app. The run finished 1 s (Express) and 19 s (standard) after the wake request. Each step ran once.
- **Cron.** Ticks missed while the app sleeps are not run. At boot the scheduler fires one catch-up tick:
  - standard: the 22:16 tick fired at 22:16:59;
  - Express: one tick at 22:45:42, after 20 missed.

  So a frequent cron on a Hibernate app runs only if the clock wakes the app at each fire time. Otherwise the app belongs on Always-on. That is gap 3.
- **The Node.js worker starts lazily**, at the first node call, not at container start.

**Observations for the design.**
- Express ignores `revisionSuffix`. Its revision is always `<app>--latest`, in single mode. Rollback there means redeploying the earlier image tag, which is also the fastest path. So the control plane keeps every deploy's image digest.
- On standard, a revision that stays active keeps running `serve --workers` against the same database. The proof deactivated v1 before testing the wake, and rollback reactivated it. The control plane should deactivate the previous revision once a new one is ready.
- Scale-to-zero waits 5–15 minutes. `scale.cooldownPeriod` can shorten that, for cost.
- **Security, to tighten before real apps.** Postgres is public for the proof: a firewall rule for the operator's IP plus "allow Azure services", which means any Azure address. Phase C moves it behind a private endpoint for the standard environment. The Express environment has no VNet, so the Postgres reachability of Hibernate apps is still open.

**Still open in phase A:** the cost after a week, read with Cost Management filtered by the tag `project=blok-cloud`. After that, the proof apps, the ACR token `azproof-pull` (it expires 2027-01-15) and the two proof databases are deleted by name.
