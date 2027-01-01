# ADR 0033: `blokctl upgrade` moves a project to a new release in one command

- Status: Accepted
- Date: 2026-12-18
- Scope: `blok-cli` (`commands/upgrade.rs`, `self_update.rs`, `release_notes.rs`, `managed.rs`,
  `deploy.rs`, `agent_docs.rs`), `blok.json` (`"blok"`), `CHANGELOG.md` (`### Upgrade`)
- Extends: the Layer 2 3-way merge of `upgrade block` and `upgrade connector`

## Context

A BLOK 3 beta ships every few days, and each one can change what a project holds: the blocks it
ejected, the catalog connectors it pinned, the `deploy init` Dockerfile (beta.6 had to tell every
app to run `deploy init` again), the `AGENTS.md` and `CLAUDE.md` its coding agents read, and the
`@blokjs/*` packages of its client. Apps such as Hybrid Pay upgraded by reading the changelog and
redoing each step by hand, so they drifted several releases behind and missed steps.

## Decision

`blokctl upgrade` does it all, in this order:

1. **The binary.** It asks GitHub for the newest release that ships this machine's binary (or
   takes `--to`), downloads it with its `.sha256`, checks it as `install.sh` does and swaps it in
   by renames beside the running file. It then runs the new binary as
   `blokctl upgrade --no-self` on the project, because the blocks, guides and templates are
   compiled into the binary: only the new one knows the new files. When GitHub cannot be reached
   it says so and upgrades the project with the binary it has.
2. **The notes.** `CHANGELOG.md` is compiled into `blokctl`. The project's `blok.json` names the
   release it is on (`"blok": "3.0.0-beta.8"`, written by `init` and by every `upgrade`), so the
   upgrade prints the `Upgrade` and `Breaking` items (whole) and the `Security`, `Changed` and
   `Removed` headlines of every release since. A release that asks the developer to act writes
   that in a `### Upgrade` section.
3. **Ejected code.** Every `@blok/*` block whose files differ from this release's goes through
   `upgrade block`; every connector in `blok.lock` whose catalog version moved goes through
   `upgrade connector` (one catalog fetch; `--skip-connectors` leaves them). A file the app
   deleted or moved is never brought back: when the release changed it, its new version goes
   to `.blok/upgrade/<path>` and it is reported as a conflict; an edited file whose eject copy
   (`.blok/blocks-base/`) is missing conflicts as a whole instead of being replaced. A conflict
   in one block never stops the others (BLOK-38).
4. **Generated files.** `AGENTS.md`, `CLAUDE.md` and the `deploy init` files are *managed*: when
   `blokctl` writes one it keeps a copy in `.blok/managed-base/<path>`, and `deploy init` keeps
   its flags in `.blok/deploy.json`. The upgrade renders each again and merges it like a block
   file: unedited files are replaced, edited ones merged, a clash left with conflict markers.
   A file written before this ADR has no copy; when it differs from the new version, the new
   version is written to `.blok/upgrade/<path>` to merge by hand and the file is not touched.
5. **Packages.** The `@blokjs/*` ranges this release's `add spa` writes are set in the app's
   `package.json` and `client/package.json` where they differ, in place (key order kept).
6. **Record and check.** `blok.json` gets the new `"blok"`, then `blokctl check` runs. When
   files are left with conflict markers, or a block file the app removed has a new version in
   `.blok/upgrade/`, the upgrade lists each as `CONFLICT <path>` and exits non-zero
   (`upgrade_conflicts`), like `git merge`; everything else is already written.

`--check` reports all of it (with the newer release's notes, read from its tag's changelog) and
writes nothing. `blokctl doctor` notes a project whose `"blok"` differs from the binary.

## Consequences

- One command per release for Hybrid Pay, Blok Forge and every app; the notes it prints are the
  steps no tool can take (minting `blok:studio` tokens, reading new error codes).
- A release must keep `CHANGELOG.md` actionable: anything an app must do goes under `### Upgrade`.
- `.blok/managed-base/` and `.blok/deploy.json` are committed with the app, like
  `.blok/blocks-base/`.
- The binary swap needs write access to the folder `blokctl` lives in; a package manager install
  gets an error naming `install.sh` instead.
- Migrations of the app's own tables stay the app's (`blokctl migrate`); BLOK's own tables are
  migrated by `serve` and `dev` at boot as before.

## Old projects in CI (BLOK-19)

Every CI run opens projects that older releases made with the `blokctl` built from the tree.
`crates/blok-cli/tests/fixtures/old-projects/<tag>/` holds one per release: `project/` (the
files git tracks in a project that release's own `blokctl` made, `.blok/blocks-base/` and
`.blok/managed-base/` included) and `fixture.json` (the commands that made it, and the routes
to call). `crates/blok-cli/tests/old_projects_e2e.rs`, part of `cargo test --workspace`, copies
each project and requires, with the new `blokctl`:

1. `check`, `test` and `upgrade --check` succeed on the project as it is, `upgrade --check`
   leaves `blok.json` alone, and `serve` boots and answers every probe;
2. `upgrade` lists no `CONFLICT`, writes this release in `blok.json`, and `check`, `test` and
   `serve` with its probes succeed again on the upgraded project.

The first fixtures are `v3.0.0-beta.1` (`init`, a Python node and workflow, `@blok/auth` on
`sql`, before `blokctl test` and blueprints existed) and `v3.0.0-beta.9` (`new --blueprint api`).

**Each release adds one**, after its tag is published:

```sh
scripts/old-project-fixture.sh v3.0.0-beta.N api      # or: <tag> init "<blokctl args>" ...
```

The script installs that release's `blokctl` with `install.sh` (SHA-256 checked), makes the
app, runs any extra `blokctl` command lines inside it, and copies its tracked files. Add the
routes to call to `"probes"` in its `fixture.json` (`{ "method", "path", "body"?, "status",
"contains"? }`, no secrets: `serve` gets a throwaway `BLOK_JWT_SECRET` and a fresh SQLite) and
run `cargo test -p blok-cli --test old_projects_e2e`. A fixture is never regenerated or edited:
when the new `blokctl` breaks one, the release fixes `blokctl`, the block or the upgrade, or
writes what the app must do under `### Upgrade` and teaches `upgrade` to do it; the test never
gets weaker.

## Addendum: an upgrade that breaks `blokctl check` fails (BLOK-208)

The upgrade merges block files, but the app's own workflows stay as the app wrote them, so a block
node that gains an error under the same id breaks them with nothing to merge. ADR 0044 now forbids
that in the blocks; `blokctl upgrade` guards it too. Before it moves the blocks it notes whether
`blokctl check` passes and the errors of every block-owned contract. When the check passed before
and fails after, the upgrade exits non-zero with `upgrade_broke_check`, after writing everything
(as with conflicts), and lists each block node whose errors grew under the same id
(`BREAKING <id> can now fail with <errors>`) with the app's own workflows that call it. Keeping
the older node behind the app's back was rejected: the block's own workflows, upgraded with it,
may need the new node, and two versions of one file would leave the block half upgraded. The
developer maps the new errors or restores the block from git, and reports the block.

## Addendum: the check keeps the query types it cannot describe (BLOK-402)

The check of step 6 describes `queries/*.sql` on a scratch SQLite, where `*.postgres.sql` migrations do not run. On an app whose
tables exist only on Postgres it wrote `.blok/queries.json` and `.blok/queries.d.ts` again with the few queries SQLite could run.
A check without `--db` that would lose the row of a query the project still has now leaves both files as they are and says so, and
`blokctl upgrade --db <postgres server>` describes them on Postgres, as `blokctl check --db` does.

## Addendum: `doctor` warns about a security fix an official block lacks (BLOK-756)

An app that nobody upgrades did not learn that a block it ejected had a security fix. `blokctl doctor` now compares the version in
`blocks/<slug>.block.json` with a list of fixes (`commands/security_fixes.rs`): block, first fixed version, and the changelog item.

- **The list is compiled in, not fetched.** `doctor` works offline and sends nothing about the app. The price: it knows only the
  fixes released up to its own version, so an app whose `blokctl` is never updated learns nothing new.
- **It warns and exits zero.** A new `blokctl` would otherwise break the CI of every app that is behind, for reasons its change did not
  bring. The warning shows next to any other failure too.
- **The version alone does not decide.** An upgrade with nothing to write leaves the old version in the manifest, so a block whose
  files are already this release's is not behind. With files the app changed, `doctor` says it cannot be sure and names them.
- **Changed files on a fixed version say nothing**: changing a block is what ejecting is for. The exception is what an upgrade left to
  the developer (its conflict markers, or a copy in `.blok/upgrade/`), since the manifest has the new version by then.
