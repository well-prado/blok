# Nitric's Azure provider: how a framework maps onto Azure Container Apps

Clone in BLOK Forge (`blok-forge/.blok/clones/nitric`), registered and indexed in TOS as `nitrictech/nitric`,
commit `f70d26d`, Apache-2.0, read 2026-12-16. Path shorthands:

| Shorthand | Path |
|---|---|
| `D/` | `cloud/azure/deploy/` |
| `TF/` | `cloud/azure/deploytf/.nitric/modules/` |
| `R/` | `cloud/azure/runtime/` |
| `C/` | `cloud/common/deploy/` |

**[inferred]** marks a reading that the code does not state.

Nitric apps declare resources in code: APIs, schedules, queues, topics, buckets, secrets and SQL databases. That
makes Nitric the closest open-source analog to a BLOK app deployed onto Azure Container Apps (ACA).

**The headline:** Nitric's Azure deploy cannot work for a user who is only Contributor. It creates custom role
definitions, role assignments and Entra app registrations for every app. The layout is worth copying; the
identity model is not.

## What it creates

There are two providers with the same design: Pulumi azure-native 2.40 (`cloud/azure/cmd/deploy/main.go:29-31`)
and CDKTF/Terraform (`TF/`).

**Per stack** (`D/deploy.go:338-427`):

- A resource group, new or given (`:367-375`).
- Only when a database is declared (`:202-326`):
  - a VNet with database, ACA and ACI subnets;
  - a private DNS zone;
  - a Postgres Flexible Server: version 14, Burstable B1ms, 32 GB, high availability off, private networking only.
- Key Vault only when secrets are declared (`:154-178`).
- One storage account only when buckets, KV or queues are declared (`:180-196`).
- Always:
  - a user-assigned identity;
  - ACR Basic with the admin user on;
  - Log Analytics;
  - the ACA managed environment (`D/containerenv.go:65-204`);
  - 13 custom role definitions (`D/roles.go:233-313`).

**Per service** (`D/service.go:148-433`):

- the image;
- an Entra app registration with a service principal and a client secret (`D/serviceprinciple.go:51-104`);
- role assignments;
- the container app;
- Easy Auth.

**Per resource**:

| Resource | Becomes |
|---|---|
| API | An APIM Consumption instance with per-operation policies (`D/api.go:109-277`) |
| Topic | Event Grid with a webhook subscription (`D/topic.go:74-101`) |
| Queue | Storage Queue (`D/queue.go:13`) |
| Schedule | Dapr cron component (`D/schedule.go:54`) |
| Database | A database on the server, plus an ACI container group that runs migrations (`D/sql.go:34-120`) |

## A service on ACA

- **The image.**
  - The user's image is wrapped so Nitric's runtime binary is the entrypoint (`C/image/wrapper.dockerfile`).
  - It is built locally for linux/amd64 and pushed (`C/image/image.go:203-223`), then referenced by digest (`:233-235`).
- **Registry access without AcrPull.** The deployer reads ACR's admin credentials (`D/containerenv.go:115,165-188`). The app's `registries` block points at them through a secret ref (`D/service.go:342-358`).
- **The spec** (`D/service.go:331-392`):
  - one active revision;
  - public ingress;
  - Dapr on;
  - min and max replicas, CPU and memory from the stack file, defaulting to 0.25 vCPU, 0.5 Gi and 0–10 replicas (`cloud/azure/common/config.go:62-67`).
- **Ordering.** Services wait for SQL migrations to finish (`:294-297`).

## What a Contributor loses

Contributor cannot write role definitions or role assignments (Azure's built-in role, not Nitric's code).

| What Nitric does | Where | What fails for a Contributor |
|---|---|---|
| Creates custom role definitions for every stack | `D/roles.go:255,295` | Every `nitric up` |
| Gives each service TagContributor on the resource group, so the runtime finds resources by tag | `D/service.go:205-217`, `R/resource/resource.go:75` | Deploy |
| Assigns one role per declared permission; blobs, queues, tables, Event Grid and Key Vault are reached only with Entra tokens | `D/policy.go:141-173` | Every data call returns 403. No account key or connection string path exists. |
| Creates Entra app registrations and client secrets per service | `D/serviceprinciple.go:43-104` | Depends on the tenant's "users can register applications" setting, not on Azure RBAC **[inferred]** |
| Uses ACR's admin user, not AcrPull | — | Nothing; this works for a Contributor **[inferred]** |

## Triggers

- **Cron.**
  - A Dapr `bindings.cron` component calls a route that carries a per-app token (`D/schedule.go:54-74`, `R/gateway/http.go:271-281`).
  - Dapr needs a running replica, so a service with a schedule gets at least 1 (`D/service.go:299-313`). That gives up scale to zero.
- **Topics.** Event Grid pushes over HTTP, so it can wake an app at zero **[inferred]** (`D/topic.go:74-88`).
  - Before wiring the subscription, the deploy polls the app until it answers the validation request (`D/service.go:76-138`).
  - That loop has no sleep, and once its context expires it never exits **[inferred]**.
- **Queues.** Pull-only, with no KEDA rule (`D/queue.go:9-19`, `D/service.go:376-379`). An app at zero is never woken for a queued message.
- **APIs.**
  - APIM sits in front, validates JWTs and calls the app with the managed identity (`D/api.go:247-274`).
  - The app's own ingress is public, behind Easy Auth.

## SQL and the deploy flow

- **SQL.**
  - One server per stack and one database per declared database (`D/sql.go:34-40`).
  - The URL reaches the app as a **plain** environment variable carrying the admin password (`D/service.go:273-279`), so every service shares the admin role.
- **`nitric up`** (`C/provider/pulumi.go:212-261`, `D/deploy.go:440-486`):
  1. Check that Pulumi and Docker are installed.
  2. Select the stack.
  3. Apply.
  4. Print the resource group link and the API URLs.
- **Stack file.** `nitric.<stack>.yaml` holds the region, the resource group and the sizes (`cloud/azure/common/config.go:25-60`).
- **State.** It lives wherever Pulumi is logged in. The Terraform variant takes `azurerm` or `pg` backends (`C/provider/terraform.go:250-291`).

## What BLOK Cloud takes

1. One resource group per stack, or deploy into a resource group we are given (`D/deploy.go:367-375`).
2. Create shared resources only when something declares them. For BLOK: Postgres only when a node declares `db` (`D/deploy.go:381-413`).
3. ACR admin credentials kept as a container-app secret. No AcrPull, which a Contributor cannot grant (`D/service.go:342-358`).
4. Deploy by image digest (`C/image/image.go:233-235`).
5. Protect internal callback routes with a random token per app in the path, with no Entra (`D/service.go:181-192`).
6. Named sizing profiles; at least 1 replica only when a wake mechanism is missing (`D/service.go:299-313`).
7. One Postgres server per stack, a database **and a role** per app, and migrations finished before the new revision takes traffic.

Traps:

- **Role assignments, custom roles and Entra registrations.** Use keys, connection strings and Postgres instead.
- **Dapr cron.** It ends scale to zero.
- **Pull queues.** Nothing wakes the app for them.
- **Secrets in plain environment variables.** Use ACA secrets.
- **Adding a VNet later.** The ACA environment joins a VNet only when a database exists (`D/containerenv.go:154-158`). Adding one later would likely recreate the environment and every app **[inferred]**, so the BLOK environment is created with its VNet on day one.
