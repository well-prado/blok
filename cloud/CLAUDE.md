# CLAUDE.md — Blok 3 Quick Reference

Read `AGENTS.md` in this project root for full node/workflow rules and the built-in modular block catalog.

## Core Commands

```bash
blokctl runtime list                                     # Check installed host runtimes
blokctl blocks list                                      # See all 8 ready-made modular blocks
blokctl add block @blok/<auth|billing|notifications|storage|queue|mail|webhooks|teams> --db <adapter>
blokctl install @blok/stripe --require-provenance        # Install Layer 1 WASI 0.2 package
blokctl runtime add <lang> --endpoint http://127.0.0.1:<port>  # Optional: connect a remote Blok gRPC sidecar
blokctl new node <domain/name@1> --runtime <nodejs|bun|python3|go|rust|java|kotlin|csharp|php|ruby|elixir|swift|dart>
blokctl new workflow <name|group/name> --method POST --path /<route> --node <domain/name@1>
blokctl connection add <provider> --name <alias> --field key=val
blokctl check && blokctl doctor
blokctl dev --port 3000                                  # Local dev + Studio (/__blok) + SQLite
blokctl serve --port 8080                                # Production/Serverless (BLOK_JWT_SECRET, DATABASE_URL, SIGTERM)
blokctl migrate new <name> && blokctl migrate up|status  # App tables in migrations/NNNN_<name>.sql
blokctl build                                            # Compile polyglot workers ahead of time
blokctl deploy init --target keda|cloudrun|fly|aws-lambda # Generate Dockerfile (workers prebuilt) + scale-to-zero manifests
blokctl obs add metrics|logging|tracing|alerting|dashboards|stack [--tier lite|full]
blokctl monitor --host http://127.0.0.1:3000 [--once]     # Real-time terminal monitor
```

## Non-Negotiable Rules

- Follow the canonical `v1/` folder layout: `nodes/v1/<node>/` and `workflows/v1/<wf>/` for ≤ 20 items, or `nodes/v1/<group>/<node>/` and `workflows/v1/<group>/<wf>/` for > 20 items.
- Reuse built-in `@blok/*` blocks before creating auth, billing, storage, queue, mail, notifications, webhooks, or teams from scratch.
- Keep node `output` schemas closed (`"additionalProperties": false`) and declare every business error in `"errors"`.
- Read external secrets from `ctx.connections` (configured via `blokctl connection add`), never `process.env` / `os.environ`.
- Keep data in the project database through `ctx.sql` (declare `"effects": ["db"]`), never in a file inside the container: replicas and redeploys would lose it.
- `${env.NAME}` in a workflow only sees `BLOK_PUBLIC_*` variables and names listed in `blok.json` `"env": [...]`.
- Never use `${auth.*}` without `"auth": { "mode": "required" }` on the trigger.
- Always run `blokctl check` and `blokctl doctor` after edits.
