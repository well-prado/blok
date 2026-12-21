# Guides

Each guide explains one topic and ships a tiny app in its `example/` folder. CI runs every example
(`crates/blok-cli/tests/guides_e2e.rs`): `blokctl check`, `doctor`, `doctor --reuse` and `test` on
it, then a real `blokctl dev` answering the requests of its `smoke.json`. So the code on these
pages runs.

| Guide | What it shows |
| --- | --- |
| [Authentication](auth/README.md) | `auth` modes, `${auth.subject}`, JWTs in `serve` and `dev`, `@blok/auth` |
| [The project database](ctx-sql/README.md) | Migrations, `db/query@1`, `db/write@1`, `ctx.sql` in a handler, tests on SQLite |
| [Queues and background jobs](queues/README.md) | `queue/enqueue@1` in a transaction, `queue` triggers, `--workers` |
| [Webhooks](webhooks/README.md) | `webhook/verify@1`, once-only handling with `once/claim@1`, `@blok/webhooks` |
| [Deploying](deploy/README.md) | `serve`, BLOK Cloud, `deploy init` for Fly, Cloud Run, KEDA and Lambda |
| [Observability](observability/README.md) | `/metrics`, OTLP traces, logs, alerts |

Still to write (Plane BLOK-24): mail, storage, teams, billing, the 13 handler languages, MCP and
agents. Until then, `AGENTS.md` and the ADRs in [docs/architecture](../architecture/README.md)
cover them.
