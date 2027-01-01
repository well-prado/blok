# Versioning and support policy

Status: **accepted** (2026-12-21), from the first release after the beta.

How BLOK numbers its releases, what each number promises, and how long a release is
supported. The shape of the files an app writes is covered in more detail by the
[schema policy](../reference/schemas.md).

## What is versioned

| What | Version | Where it is recorded |
| --- | --- | --- |
| BLOK itself: `blokctl`, the Rust crates, the `blokctl` image, `@blokjs/*` client packages | One version for all, `3.MINOR.PATCH`, git tag `vX.Y.Z` | `Cargo.toml` `workspace.package.version`, [CHANGELOG.md](../../CHANGELOG.md); a project records the release it was last upgraded with in `blok.json` `"blok"` |
| Workflow, contract and `blok.json` schemas | Schema major (`v1`) | [`schemas/v1/`](../../schemas/v1/), each with a stable `$id`, [schema policy](../reference/schemas.md) |
| A node contract | The `@N` of its id (`orders/create@1`) | The contract `id` |
| A workflow | The major of its `"version"` (`workflows/orders@1`) | The workflow file |
| An official block (`@blok/auth`, ...) | Its own semver | `blok.lock` (`blocks`) |
| A catalog connector, recipe, blueprint or node | Its own semver | `blok.lock` (`connectors`, `recipes`, `nodes`) |
| A Layer 1 WASI package | Its own semver, SRI pinned | `blok.lock` |

## BLOK releases (blokctl and the crates)

BLOK follows [Semantic Versioning 2.0](https://semver.org/spec/v2.0.0.html) from `3.0.0`:

- **Patch** (`3.1.Y`): bug and security fixes. Nothing an app wrote changes meaning; no `### Upgrade`
  item is required, though a fix may add one (for example "redeploy to get the fix").
- **Minor** (`3.Y.0`): new commands, flags, built-in nodes, fields, trigger kinds, block versions.
  Only additions under schema v1; a deprecation is announced, never a removal. Each change an app
  must act on has an `### Upgrade` item in the CHANGELOG, which `blokctl upgrade` prints.
- **Major** (`4.0.0`): may change the schemas (v2), remove deprecated fields and commands, and change
  defaults. It comes with an upgrade guide written from the
  [template](upgrade-guide-template.md) and a `blokctl upgrade` path.

While BLOK is `3.0.0-beta.N`, a beta may still break; each break is a `**Breaking**` headline with an
`### Upgrade` item, and `blokctl upgrade` prints them for every beta a project moves through.

What counts as the public interface: the `blokctl` commands and flags (see the
[CLI reference](../reference/cli.md)), the three schemas, the handler interface of every language
(`execute(input, ctx)`, `ctx.sql`, `ctx.connections`, `ctx.stepKey`, `ctx.attempt`,
`ctx.stepStarts`, error codes), the HTTP answers the host gives (`/health`, `/ready`, error bodies,
status codes), the built-in nodes' contracts, and the environment variables named in `AGENTS.md`.
The Rust crates' APIs are internal unless a crate's README says otherwise; Studio's API under
`/__blok` is internal.

## Contracts

A node's id carries its major: `orders/create@1`. Inside one major a contract may only:

- add an optional input field, or accept more values of one;
- add an output field (a caller never sees fewer fields);
- add an error code that the caller could not have triggered before (a new optional input);
- fix a description.

Anything else (a required input, a removed or renamed output field, a new error for an old input,
another effect) is a new major: `orders/create@2` beside `@1`, so workflows move one by one.
`blokctl check` checks every workflow against the contract it names, so a breaking edit in place is
caught at the next check; a durable run finishes on the workflow version it started with (ADR 0022).

The built-in nodes (`db/query@1`, `http/request@1`, the standard library) follow the same rule, and
are part of BLOK's public interface: a breaking change is a new `@2` in a minor release, with `@1`
kept for the rest of BLOK 3.

## Blocks, connectors, recipes and catalog nodes

Ejected code (a block, a connector, a catalog node) has its own semver, pinned in `blok.lock`:

- **Patch**: a fix that keeps every contract and table. `blokctl upgrade` takes it, 3-way merged with
  the app's edits.
- **Minor**: new nodes, workflows or optional fields; new migrations that only add.
- **Major**: a contract major, a migration that changes or drops something, a renamed route. The
  block's CHANGELOG section says what to do, as an instruction to the app's author.

A block's migrations are numbered and never edited once released (ADR 0029, ADR 0044).

## Support window

- The **latest minor** of BLOK 3 gets every fix.
- The **previous minor** gets security fixes and fixes for data loss or wrong money for **6 months**
  after the next minor ships.
- After a new major ships, the last minor of the previous major gets security fixes for
  **12 months**, and blokctl of the new major keeps reading the previous schema major for that time.
- Betas get no fixes once the next beta ships: upgrade.
- BLOK Cloud builds apps on the latest BLOK release image (`BLOK_CLOUD_BASE_IMAGE`).

## Writing the CHANGELOG for a release

Each release section (`## [3.Y.Z] - YYYY-MM-DD`) has the headings `### Breaking`, `### Security`,
`### Added`, `### Changed`, `### Fixed`, `### Removed`, `### Internal` as needed, and
`### Upgrade` with one item per thing an app must do. `blokctl upgrade` prints the `### Upgrade` items
and the `Breaking`, `Security`, `Changed` and `Removed` headlines of every release a project moves
through, so write each item as an instruction to the app's author. The first release after the beta
also gets a guide from the [upgrade guide template](upgrade-guide-template.md).

A `### Security` item about an official block names it (`@blok/auth`) and gets an entry in `SECURITY_FIXES`
(`crates/blok-cli/src/commands/security_fixes.rs`) with the first version of the block that has the fix. `blokctl doctor` warns
from that list, in the words of the item's headline; a test fails while an entry is missing.
