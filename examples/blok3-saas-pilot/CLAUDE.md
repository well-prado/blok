# CLAUDE.md — Blok 3 Quick Reference

Read `AGENTS.md` in this project root for full node/workflow rules and the built-in modular block catalog.

## Core Commands

```bash
blokctl runtime list                                     # Check installed host runtimes
blokctl blocks list                                      # See all 8 ready-made modular blocks
blokctl add block @blok/<auth|billing|notifications|storage|queue|mail|webhooks|teams> --db <adapter>
blokctl install @blok/stripe --require-provenance        # Install Layer 1 WASI 0.2 package
blokctl runtime add <lang> --endpoint http://127.0.0.1:<port>  # Connect any Blok gRPC sidecar runtime
blokctl new node <domain/name@1> --runtime <nodejs|bun|python3|go|rust|java|kotlin|csharp|php|ruby|elixir|swift|dart>
blokctl new workflow <name> --method POST --path /<route> --node <domain/name@1>
blokctl connection add <provider> --name <alias> --field key=val
blokctl check && blokctl doctor
blokctl dev --port 3000                                  # Local dev + Studio (/__blok) + SQLite
blokctl serve --port 8080                                # Production/Serverless (BLOK_JWT_SECRET, DATABASE_URL, SIGTERM)
blokctl deploy init --target keda|cloudrun|fly|aws-lambda # Generate Dockerfile + scale-to-zero manifests
blokctl obs add metrics|logging|tracing|alerting|dashboards|stack [--tier lite|full]
blokctl monitor --host http://127.0.0.1:3000 [--once]     # Real-time terminal monitor
```

## Non-Negotiable Rules

- Reuse built-in `@blok/*` blocks before creating auth, billing, storage, queue, mail, notifications, webhooks, or teams from scratch.
- Keep node `output` schemas closed (`"additionalProperties": false`) and declare every business error in `"errors"`.
- Read external secrets from `ctx.connections` (configured via `blokctl connection add`), never `process.env` / `os.environ`.
- Never use `${auth.*}` without `"auth": { "mode": "required" }` on the trigger.
- Always run `blokctl check` and `blokctl doctor` after edits.
