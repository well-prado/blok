# ADR 0034: Blueprints, a whole system in one command

- Status: Accepted
- Date: 2026-12-19
- Scope: `blok-cli` (`commands/blueprint.rs`, `commands/blueprint_resources.rs`, `catalog.rs`,
  `lib.rs`, `blueprints/*.json`), `blok-registry` (`lockfile.rs`)
- Builds on: ADR 0020 (the project database is the host's), ADR 0029 (app migrations),
  ADR 0032 (`db/query@1` and `db/write@1`)
- Plane: BLOK-62 (station 9 of the node catalog plan)

## Context

BLOK 3 has the parts of a real system: eight `@blok` blocks, catalog connectors and recipes,
built-in nodes for SQL, a page app, observability and deploy files. Putting them together is still
a list of a dozen commands and a CRUD layer written by hand for every entity, and agents write that
layer as custom nodes that only call `ctx.sql` (173 of HybridPay's 379 handlers do just that). The
goal of the node catalog plan is a complex system up in 24 hours, made of tested parts.

## Decision

A blueprint is a `blueprint.json` (format `1`) that names a system's parts:

```json
{
  "blueprint": 1, "name": "saas", "version": "1.0.0", "description": "..",
  "runtimes": ["runtime.nodejs", "runtime.bun"],
  "blocks": ["@blok/auth", "@blok/teams", "@blok/mail:smtp"],
  "connectors": [], "recipes": [], "nodes": [],
  "resources": [{ "name": "projects", "fields": ["name:string", "archived:boolean?"] }],
  "files": { "workflows/v1/auth/signup/signup.json": { "..": ".." } },
  "spa": true,
  "observability": { "modules": ["metrics", "logging", "tracing", "stack"], "tier": "lite" },
  "deploy": "cloudrun",
  "env": ["BLOK_PUBLIC_APP_NAME"],
  "setup": ["What is left for a person to do."]
}
```

`blokctl new <app> --blueprint <name> [--from <catalog>]` runs `init` with its runtimes (without the
hello-world starter), then adds, in order: blocks (on `sql` when the block keeps data, else its first
adapter, or the one after `:`), connectors and recipes from the catalog, the blueprint's `files`,
its `resources`, the page app, observability modules and `deploy init`. It adds `env` to
`blok.json`, pins the blueprint (version, source, digest of its `blueprint.json`) under
`blueprints` in `blok.lock`, runs `blokctl check` and prints the setup left. A blueprint is checked
before anything is written: unknown keys, another format, a field without a known type or a name
`id`, `owner`, `created_at` or `updated_at`, a file outside the app.

- **Official blueprints ship in the binary**: `api`, `saas`, `internal-tool`, `event-pipeline`.
  A test creates each one and requires `blokctl check` and `blokctl doctor` to pass.
- **A catalog adds its own**: `index.json` `blueprints` entries (`name`, `version`,
  `description`, `path`), each folder holding `blueprint.json` and an optional `files/` folder
  copied into the app (a file the app has is kept unless `--force`).
- **`resources` are served by built-in nodes, not by handlers.** Each entity gets a numbered
  migration, `queries/<r>/{list,get,create,update,delete}.sql`, `schemas/<r>.json` (the row, closed)
  and five routes under `workflows/v1/<r>/`. Every route requires a signed-in user and only
  touches rows whose `owner` is `${auth.subject}`; another user's row answers 404 `not_found`.
  `PATCH` changes the fields sent (`COALESCE`), a broken constraint answers 400. Types are
  `string`, `integer`, `number`, `boolean`, `?` when optional; the SQL is the same on SQLite and
  Postgres.
- **Ids come from the stdlib's `id/uuid@1`, version 7** (BLOK-69): time-ordered, so a list pages
  on `id` alone. A durable run journals it, so a retry keeps the id.
- **Lists page by key**: `GET /<r>` reads 51 rows `WHERE id < :after ORDER BY id DESC` after
  `data/cursor@1`, and `data/page@1` answers `{items, hasMore, nextCursor}` (50 a page; the next
  with `?cursor=`, a forged one answers 400 `invalid_cursor`).
- **Booleans are kept as 0 or 1** (`INTEGER`, written through `CAST(:x AS INTEGER)`): a `BOOLEAN`
  column on SQLite reaches sqlx's `Any` driver as a type it cannot read, and the step retries
  forever (BLOK-71). They go back to `BOOLEAN` when that is fixed.

## Consequences

- A new system is one command, and everything it made is the app's own code, changed like any
  other: the blueprint is not a runtime dependency.
- The format names `nodes` (catalog nodes) already; this blokctl prints them as pending until the
  node catalog (BLOK-70) can add them. Workflows composed of workflows (BLOK-65) will let
  blueprints carry whole features as steps.
- Timestamps are text in the database's own format (`2026-12-19 14:33:24` on SQLite, with
  microseconds and offset on Postgres).
