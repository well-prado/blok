# All guides

One guide per topic, for a developer building an app with BLOK 3 and `blokctl`.
Each one says what the feature is for, the commands, the files they write, a
complete example you can paste into a terminal, how to test it, and the
mistakes to avoid. Start with [writing a workflow](workflows.md) and [testing](testing.md);
the others can be read in any order.

| Guide | What it covers |
|---|---|
| [Writing a workflow](workflows.md) | Steps, templates, `if`, `each`, `parallel`, `transaction`, `catch`, `undo`, and a workflow as a step. |
| [Ready parts](catalog.md) | Built-in nodes, blocks, connectors, recipes and blueprints: finding one, adding it, upgrading it. |
| [Testing an app](testing.md) | `blokctl test` for nodes and routes, rules checked on generated inputs, crashes on purpose, CI. |
| [Auth](auth.md) | `@blok/auth`: sign-up, login, tokens, protecting routes with `auth`, dev vs production tokens. |
| [Sign in with Google, GitHub and Apple](social-sign-in.md) | `@blok/auth --with social`: the buttons, the clients to make, and what happens when two accounts share an e-mail. |
| [Users per tenant](auth-tenants.md) | `@blok/auth --with tenants`: the same e-mail in two shops, resellers or companies is two accounts. |
| [The project database](database.md) | Migrations, `queries/` with `db/query@1` and `db/write@1`, `ctx.sql` in a node, `transaction` blocks. |
| [A modular project](modular-projects.md) | The rules an example app follows, the commands that check them, and how to compare a port with its original. |
| [Queues and crons](queues.md) | `queue/enqueue@1`, queue and cron triggers, `@blok/queue`, `--workers`, retries. |
| [Mail](mail.md) | `@blok/mail` (Resend or SMTP), the dev outbox, sending from your own workflow. |
| [Storage](storage.md) | `@blok/storage`: signed upload URLs, keys derived from the caller. |
| [Object storage](objects.md) | `blokctl objects`: BLOK's own S3 server, access keys, replicas, scrub, backup. |
| [Webhooks](webhooks.md) | Receiving signed webhooks with a trigger `signature`; sending them with `@blok/webhooks`. |
| [Teams](teams.md) | `@blok/teams`: teams, members, per-team roles checked in SQL. |
| [Billing and money](billing.md) | `@blok/billing`, idempotency keys, rate limits, integer cents, `ctx.stepKey` for payment providers. |
| [One limit for a whole API](request-limits.md) | blok.json `rateLimits`: one allowance over many routes, by key, with `x-ratelimit-*` on each answer. |
| [BLOK Cloud](blok-cloud.md) | `blokctl cloud deploy`: the hosted option, from the first deploy to domains, environments, rollbacks and backups. |
| [Deploying from your own pipeline](pipelines.md) | GitLab CI, Bitbucket Pipelines and GitHub Actions that test the app and publish it on BLOK Cloud, from a closed network too. |
| [Deploy](deploy.md) | `blokctl deploy init` for KEDA, Cloud Run, Fly.io, AWS Lambda, Azure, Docker Compose and `systemd`, with Studio beside the app; `blokctl serve` in production. |
| [One server](vps.md) | A Linux machine with `systemd`, Postgres, HTTPS and a nightly backup you have restored. |
| [Observability](observability.md) | `blokctl obs`: Prometheus metrics, JSON logs, OTLP traces, alerts, Grafana, `blokctl monitor`. |
| [Metrics, logs and alerts kept by the app](own-observability.md) | `obs add metrics\|logging\|alerting --backend blok`: no Prometheus, Loki or Alertmanager. |
| [13 languages](languages.md) | Node handlers in Node.js, Bun, Python, Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C# and Dart. |
| [MCP and agents](mcp.md) | The `mcp` trigger: workflows as tools for AI agents on `POST /mcp`. |
| [Building with an AI agent](building-with-agents.md) | `blokctl mcp`: an agent without a terminal writes a workflow in a draft, tests it and fixes a failed run; you apply it. |
| [Realtime](realtime.md) | WebSocket and SSE channels, presence, and a node that decides who may use each channel. |
| [Routes that answer as things happen](live-routes.md) | `live` on an http trigger: a stream or a long poll that moves when a channel speaks; `realtime/publish@1`. |
| [Studio on your computer](studio.md) | `npx blokctl studio`: one command starts the app and opens its Studio in the browser. |
| [Working on a workflow in Studio](studio-workflows.md) | See, change, try, save and test a workflow in the browser, and how the change reaches production through Git. |
| [The Studio API](studio-api.md) | `/__blok/api/v1`: one run on its own workflow, each step with its state and output, for a screen or a script of yours. |
| [Answers that arrive in pieces](streamed-answers.md) | `stream` on an http trigger: a node sends its text while it still writes it, with `ctx.write`. |
| [Background work that starts at once](channel-triggers.md) | `channel` trigger: a workflow that runs a few milliseconds after a commit tells its channel. |
| [What AI costs](ai-costs.md) | Tokens and cost of model calls by run, workflow and day; `ai` in blok.json: prices, and a limit by month. |
| [Is the AI step any good?](evaluating-ai.md) | `blokctl eval`: fifty cases, a score for each, and what changed since the last round, before a new model or text goes out. |
| [Once per published version](releases.md) | `release` trigger: one run for each version, for a sync or a backfill. |
| [When a run fails](failed-runs.md) | `runs` trigger: one workflow hears of every run that failed, for a mail, a message or a ticket. |
| [Pausing a workflow](pausing.md) | A workflow starts nothing until you resume it, on every replica; and `"off": true`, which turns one step off. |
| [Content BLOK must not store](storing-nothing.md) | `"neverStore": true`: a run or a step whose values are in no table, trace or log, and what a crash then costs; `"continuous": true`: polled routes and busy crons that leave no run each. |
| [Stopping a run](stopping-runs.md) | `run/cancel@1`, `blokctl cancel` and the API: a run stops, undoes its steps and ends `cancelled`. |
| [Time limits](time-limits.md) | `timeout` on a workflow: how long a whole run may take, with or without its waits, and what happens then. |
| [Asking a person](approvals.md) | `@blok/approvals`: a step that waits for somebody to approve, write or fill a form, with a time limit. |
| [An AI agent](agents.md) | `@blok/agent`: an agent that remembers, uses your workflows as tools, asks a person first and stops at its limits. |
| [Running a run again](running-again.md) | `rerun`: the same input on the fixed workflow, one run or all that failed with an error. |
| [Finding a run](finding-runs.md) | `"tags"` on a workflow, and runs found by order, state, time or person; compare, export, delete. |
| [Socket.IO clients](socketio.md) | `realtime.socketio`: a node lets a Socket.IO client in, others answer its events, channels reach it as events. |
| [Forms](forms.md) | `form` on an http trigger: a page made from the `body` schema, without JavaScript, with the errors beside their fields and a captcha. |
| [Long and binary bodies](streaming.md) | `lines` on an http trigger: an NDJSON body of any length, taken while it arrives; `${request.rawBase64}`. |
| [Requests that talk both ways](two-way-requests.md) | `frames` on an http trigger: a client that keeps its request open and waits for the answer to each message. |
| [Calling an outside service](outside-services.md) | `http/request@1`: a key in a header or in the address, downloading a file, sending files and forms. |
| [Connections and secrets](connections.md) | `blokctl connection`: the keys your steps use, on your machine, in production and in tests, and how to change one without a restart. |
| [Connected accounts](connected-accounts.md) | Gmail, Outlook, HubSpot and others by OAuth: sign in once, BLOK renews the token. |
| [A connection for each customer](customer-connections.md) | `sealed`: customers connect their own Slack, Stripe or Google, and each call gets the right token. |
| [Bringing workflows from n8n](import-n8n.md) | `blokctl import n8n`: an exported workflow becomes a BLOK one, with a report of what is missing. |
| [Edge](edge.md) | HTTPS in front of your apps: `blok.json` `"edge"`, `blokctl edge`, certificates, ACME, upgrades without downtime. |
| [OpenID Connect provider](oidc-provider.md) | One sign-in for all your apps: `@blok/auth --with provider` and `--with oidc`. |
| [Query builders](query-builders.md) | A builder such as Kysely that renders SQL for `ctx.sql`, when a fixed query is not enough. |
| [Dashboards in Studio](studio-dashboards.md) | `dashboards/*.json`, the BLOK overview, importing a Grafana dashboard. |

## The examples are tested

Every example in these guides runs in CI, against the `blokctl` built from the
same commit, so what you read here works on that version. In each guide:

- a code block whose info string holds `guide-test` (` ```bash guide-test `) is
  a step the test runs, in order, in one shell, from an empty folder;
- a code block with `file=<path>` (` ```json file=workflows/v1/x/x.json `) is a
  file the test writes there before the next step;
- other blocks are illustrations and are not run.

The test is `crates/blok-cli/tests/guides_e2e.rs`. A step that exits with an
error fails the guide. Steps that need a language toolchain (`requires=go`) run
where it is installed and in the polyglot CI job. Run one guide, or all:

```bash
cargo test -p blok-cli --test guides_e2e guide_auth
cargo test -p blok-cli --test guides_e2e
```

The [one-server guide](vps.md) changes the machine it runs on, so it has its own workflow
(`.github/workflows/vps.yml`), on a fresh Ubuntu.

Port `3000` in a step is replaced with a free port, so guides run side by side.
The steps call `curl`, `jq` and (for webhooks) `openssl`.

When you change a guide, run its test; when you add one, add it to `GUIDES` in
the test file and to the table above.

## More

- Reference: [CLI](../reference/cli.md), [blok.json](../reference/blok-json.md),
  [workflows](../reference/workflow.md), [node contracts](../reference/contract.md),
  [node test files](../reference/node-test.md), [JSON schemas](../reference/schemas.md)
- [Versioning and upgrades](../releases/versioning.md)
- [Architecture decisions](../architecture/README.md)
