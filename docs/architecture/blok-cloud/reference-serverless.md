# Knative Serving, the KEDA HTTP add-on and kamal-proxy: serverless mechanics, for designing BLOK Cloud

These three projects are cloned in BLOK Forge (`blok-forge/.blok/clones/{serving,http-add-on,kamal-proxy}`), registered and indexed in TOS:

| Project | Commit | License |
|---|---|---|
| `knative/serving` | `2d1171e` | Apache-2.0 |
| `kedacore/http-add-on` | `9fbf7be` | Apache-2.0 |
| `basecamp/kamal-proxy` | `3d5e0fb` | MIT |

Read 2026-12-16. Paths are relative to each clone. **[inferred]** marks a reading of mine; **[unverified]** marks a claim about KEDA core or Azure Container Apps, neither of which is cloned.

## Holding a request while an app scales from zero

**Knative activator**

1. At zero replicas the revision's traffic goes to the activator (`pkg/reconciler/autoscaling/kpa/kpa.go:128-141`).
2. Each request blocks in `throttler.Try` (`pkg/activator/handler/handler.go:112-133`). The queue holds 10,000 requests per revision (`pkg/activator/net/throttler.go:55,553`).
3. The first request sends a stat to the autoscaler at once, so it does not wait for the next scrape (`pkg/activator/handler/concurrency_reporter.go:135-151`).
4. The activator watches Endpoints and probes each pod every 200 ms (`pkg/activator/net/revision_backends.go:91-95,174-210`).
5. The whole wait runs under the revision's `timeoutSeconds`, 300 s by default (`cmd/activator/main.go:250-264`). Past it the client gets 504 (`pkg/http/handler/timeout.go:303-308`). A full queue answers 503.

**KEDA interceptor**

1. Handler chain: Counting → ColdStart → EndpointResolver (`interceptor/proxy.go:72-86`).
2. `WaitForReady` blocks until an EndpointSlice is Ready, meaning the app's own readiness probe passed (`pkg/k8s/ready_endpoints_cache.go:78-131,209-213`).
3. The wait has no limit by default (`interceptor/config/timeouts.go:12-24`). It drops to 30 s when a fallback service exists (`interceptor/middleware/endpoint_resolver.go:18,57-61`).
4. On timeout the client gets 504 "backend not ready" (`:89-119`). Every response carries `X-KEDA-HTTP-Cold-Start`.
5. Held requests are what drive the scale-up from zero (`interceptor/middleware/cold_start.go:30-31`, `scaler/handlers.go:84-118`).

## Scaling to zero without dropping requests

**Knative defaults** (`pkg/autoscaler/config/config.go:44-60`)

| Setting | Default |
|---|---|
| Stable window | 60 s |
| Panic window | 6 s |
| Scale-to-zero grace period | 30 s |

- Desired pods = in-flight requests (or requests per second) divided by the target. It is computed separately for the stable window and the panic window (`pkg/autoscaler/scaling/autoscaler.go:166-208`).
- Reaching zero takes about 90 s without traffic **[inferred]**. The activator is put back in the request path before the last pod goes (`kpa/scaler.go:174-298`).
- Draining a pod (`pkg/reconciler/revision/resources/deploy.go:66-77`, `vendor/knative.dev/pkg/network/handlers/drain.go:91-130`):
  1. PreStop calls queue-proxy `/wait-for-drain`.
  2. Queue-proxy fails its probes.
  3. It waits until 30 s pass with no new request.

**KEDA HTTP add-on**

- A request in flight keeps the app active (`interceptor/middleware/counting.go:38-46`).
- Scale-down is left to KEDA's `cooldownPeriod`, which defaults to 300 s **[unverified]**.

## Revisions, tags and traffic: previews and instant rollback

- **Revisions** are immutable (`pkg/apis/serving/v1/revision_types.go:31`).
- **A Route** is a list of traffic targets: a tag, a revision and a percent (`pkg/apis/serving/v1/route_types.go:66-104`).
- **Tag hostnames**: a tag gets the hostname `{{.Tag}}-{{.Name}}`, then the domain template is applied (`vendor/knative.dev/networking/pkg/config/config.go:56-60`, `pkg/reconciler/route/domains/domains.go:146-163`). Each tag gets its own ingress rule (`pkg/reconciler/route/resources/ingress.go:168-235`).
- **Preview URLs**: a tag at 0 % gets its own URL and takes no production traffic (`ingress.go:329-331`). That is the preview mechanism.
- **Rollback** only moves traffic back to an older revision. Garbage collection keeps at least 20 inactive revisions and 48 h by default (`pkg/gc/config.go:63-65`).

Azure Container Apps offers the same model through revision labels and traffic weights **[unverified here; see the Azure research]**.

## kamal-proxy: the model for BLOK's own edge router

**Deploy swap** (`internal/server/router.go:157-183,373-415`):

1. Build a new load balancer and wait until it is healthy, 30 s by default. If it never is, nothing is installed and the old target keeps serving.
2. Install it atomically.
3. Drain the old target.

**Drain** (`internal/server/target.go:186-215`):

- WebSockets are cancelled at once.
- Requests already in flight get `DrainTimeout`, 30 s by default (`internal/server/service.go:36`).

**Health check**: `/up` every 1 s with a 5 s timeout (`service.go:40-43`, `internal/server/health_check.go:109-111`).

**Pause, resume and stop** (`service.go:455-525`, `internal/server/pause_controller.go:84-130`):

- Pause holds new requests and drains the old ones. After 30 s the held requests get 504.
- Stop answers 503.

Pause-and-hold is the cold-start hold that a self-hosted scale-to-zero needs.

**Other features**:

- Rollout and canary by cookie hash with an allowlist (`internal/server/rollout_controller.go:9-70`).
- A host map with `*.domain` wildcards (`internal/server/service_map.go:142-157`).
- On-demand TLS through an ask-URL (`internal/server/tls_on_demand.go:83-86`). There are no wildcard certificates through ACME (`service.go:560-564`).
- A state snapshot restored at startup (`router.go:105-118`).

**What kamal-proxy lacks**: counting requests, detecting idleness, waking a stopped app, and wildcard certificates for previews (DNS-01). Phase 1 of the BLOK Cloud plan must add them for the self-hosted path.

## Waking an app from its own database

The http-add-on clone never mentions the KEDA `postgresql` scaler. KEDA core is not cloned, so all of the following is **[unverified]**:

- A ScaledObject is active while *any* of its triggers is active.
- The `postgresql` scaler runs a query every `pollingInterval` (30 s by default) and compares the result with `activationTargetQueryValue`.

An HTTP rule plus a Postgres rule that counts work due within a lead window would wake a BLOK app for a request, a due durable run, a queued job or a cron tick **[inferred]**. For crons to count, each cron must store its next due time in a row, as `blok_runs.next_at_ms` already does for runs.

## What BLOK Cloud needs, and who provides it

| Mechanic | Azure Container Apps | Self-hosted (ADR 0021 path) |
|---|---|---|
| Hold requests during a cold start | Its HTTP scaling and Envoy ingress **[measure it]** | Build: the kamal-proxy pause pattern plus a wake |
| Wake on due work in the database | A KEDA `postgresql` custom scale rule, plus a "due work" query in BLOK | Build: a poller or `LISTEN` that wakes the app |
| Preview URL per branch | Revision labels | Build: a wildcard host map plus a DNS-01 wildcard certificate |
| Instant rollback | Traffic between revisions | Build: keep the old target registered and swap it back |
| Drain | SIGTERM plus a grace period; BLOK already drains on SIGTERM | The router drains (`target.go:186-215`), and so does the app |
| Scale to zero only when idle | Free for HTTP. A running run or a held queue lease must count as active, through the same query | Build, using Knative's stable window plus grace period as the model |
