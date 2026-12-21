# Upgrading to BLOK <X.Y.0>

<!--
Template for a release's upgrade guide (Plane BLOK-20). Copy it to docs/releases/upgrade-<X.Y>.md for
a major release, the first release after the beta, or any minor with more than a few `### Upgrade`
items, and link it from that release's CHANGELOG section. Write every item as an instruction to an
app's author; say how to tell whether it applies. Delete these comments.
-->

From: `<previous release>` · To: `<this release>` · Schema: `v1` (unchanged) | `v1 → v2`

## In one command

```bash
blokctl upgrade --check      # what this release changes in this project
blokctl upgrade              # blokctl, blocks, connectors, AGENTS.md/CLAUDE.md, deploy files, @blokjs/*
blokctl check && blokctl doctor && blokctl doctor --reuse && blokctl test
```

`blokctl upgrade` does everything below marked **(automatic)**. The rest needs you.

## Before you start

- Supported from: `<oldest release this guide covers>`. From an older one, upgrade to `<that>`
  first.
- Commit or stash your changes: `upgrade` 3-way merges ejected files and stops on a conflict.
- Durable runs in flight finish on the workflow version they started with (ADR 0022); drain or let
  them finish if a change below touches their nodes.

## Breaking changes

### <Short title of the change>

- **Applies if:** <how to tell: a field in blok.json, a node in use, a language>.
- **What changed:** <one paragraph, the old and the new behaviour>.
- **Do:** <the steps, with the exact edit>. **(automatic)** if `blokctl upgrade` does it.

```diff
- "old": "value"
+ "new": "value"
```

## Deprecations

| Deprecated | Use instead | Removed in |
| --- | --- | --- |
| <field or command> | <replacement> | <major> |

## Blocks and connectors

| Block | From | To | Notes |
| --- | --- | --- | --- |
| `@blok/<name>` | `<x>` | `<y>` | <migrations it adds; its UPGRADE.md> |

## Database

New migrations this release's blocks bring, and whether they lock a large table. `blokctl migrate
status` lists them; `serve` applies them at boot.

## Deploy

- Regenerate deploy files when: <...> (`blokctl deploy init --target <t>` or `blokctl upgrade`).
- BLOK Cloud: <what the panel does; whether a redeploy is needed>.

## Checking the upgrade

- `blokctl check`, `blokctl doctor`, `blokctl doctor --reuse` and `blokctl test` pass.
- <A route or a run to try by hand.>

## Getting help

Open an issue with `blokctl upgrade --check` output and `blokctl doctor --json`.
