# BLOK documentation

BLOK 3 builds backends from **nodes** (one closed contract and one handler, in any of 13
languages) wired by **workflows** (JSON that says which nodes run, in what order, on what event).
`blokctl` checks the whole app statically, runs it in development with Studio, tests every node in
its own language, and serves it in production.

## Start

- [Getting started](getting-started.md): install `blokctl`, create an app, add a node and a route.
- [Concepts](concepts.md): node, workflow, trigger, contract, effects, the journal and durable runs.

## Guides

Each with a tiny app CI runs: [auth](guides/auth/README.md), [the project database
(`ctx.sql`)](guides/ctx-sql/README.md), [queues](guides/queues/README.md),
[webhooks](guides/webhooks/README.md), [deploy](guides/deploy/README.md),
[observability](guides/observability/README.md). [All guides](guides/README.md).

## Reference

Generated from the code by `blokctl reference`, checked in CI:

- [CLI reference](reference/cli.md): every `blokctl` command and option.
- [Workflow and contract schemas](reference/schemas.md) (v1) and [blok.json](reference/blok-json.md).
- [Schema policy](reference/schema-policy.md): what may change in a minor or a patch.

The full authoring rules, for people and coding agents alike, are in [AGENTS.md](../AGENTS.md)
(`blokctl init` copies one into every app).

## Releases

- [Versioning and support policy](releases/versioning.md)
- [Upgrade guide template](releases/upgrade-guide-template.md)
- [CHANGELOG](../CHANGELOG.md); `blokctl upgrade --check` prints what a release changes in your app.

## Design

- [Architecture decisions (ADRs)](architecture/README.md): why BLOK works the way it does.
- [History](history/README.md): the TypeScript line (Blok 1 and 2), kept for the record.
- The documentation site in [site/](site/README.md) is a BLOK app serving these pages.
