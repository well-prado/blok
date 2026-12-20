# Blok 3 Builder Plugin

Official Antigravity / Agent Skills bundle for building modular applications, custom nodes,
and workflows on the **Blok 3 native Rust core** (`blokctl`).

## Install in Claude Code

```bash
claude plugin marketplace add well-prado/blok
claude plugin install blok-3@blok
```

Inside a Claude Code session the same two steps are `/plugin marketplace add well-prado/blok` and
`/plugin install blok-3@blok`. `claude plugin marketplace update blok` fetches a newer version.
The skill tells Claude how to build with `blokctl`; install `blokctl` itself as the
[main README](../../README.md#installation) shows.

## Included

- **Rule (`rules/AGENTS.md`):** Always-on guardrails for closed node contracts, S10 connections,
  the reuse ladder (built-in node, `@blok/*` block, catalog node, then a custom node whose contract
  says why), and `blokctl check` / `doctor` / `doctor --reuse` verification.
- **Skill (`skills/blok-builder/SKILL.md`):** Complete 5-step builder guide including the
  built-in 8 modular blocks + WASI 0.2 package catalog, application selection matrix,
  Node.js / Bun / Python 3 handler templates, and canonical workflow patterns.
