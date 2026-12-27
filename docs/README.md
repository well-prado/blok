# BLOK documentation

BLOK 3 builds backends from **nodes** (one closed contract and one handler, in any of 13
languages) wired by **workflows** (JSON that says which nodes run, in what order, on what event).
`blokctl` checks the whole app statically, runs it in development with Studio, tests every node in
its own language, and serves it in production.

## Start

- [Getting started](getting-started.md): install `blokctl`, create an app, add a node and a route.
- [Concepts](concepts.md): node, workflow, trigger, contract, effects, the journal and durable runs.

## Guides

One per topic, each with an example CI runs. The ones to begin with:

- **Build**: [writing a workflow](guides/workflows.md), [ready parts](guides/catalog.md), [testing](guides/testing.md),
  [the project database](guides/database.md), [auth](guides/auth.md), [queues and crons](guides/queues.md),
  [mail](guides/mail.md), [forms](guides/forms.md), [the 13 languages](guides/languages.md).
- **Connect**: [connections and secrets](guides/connections.md), [accounts people sign in to](guides/connected-accounts.md),
  [webhooks](guides/webhooks.md), [bringing workflows from n8n](guides/import-n8n.md).
- **AI**: [an AI agent as a step](guides/agents.md), [workflows as tools (MCP)](guides/mcp.md),
  [building with a coding agent](guides/building-with-agents.md).
- **Look and publish**: [Studio](guides/studio.md), [BLOK Cloud](guides/blok-cloud.md), [deploying anywhere else](guides/deploy.md),
  [observability](guides/observability.md).

[All guides](guides/README.md).

## Reference

Generated from the code by `blokctl reference`, checked in CI:

- [CLI reference](reference/cli.md): every `blokctl` command and option.
- The files an app writes: [blok.json](reference/blok-json.md), [workflows](reference/workflow.md),
  [node contracts](reference/contract.md) and [node tests](reference/node-test.md), from the
  v1 JSON Schemas in [schemas/v1/](../schemas/v1/).
- [Schemas v1](reference/schemas.md): what may change in a minor or a patch.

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
