# Blok 3 Authoring Rules (Always Active)

When working in a Blok 3 project (contains `blok.json`) or building a new app with `blokctl`:

- **Check built-in modular blocks first** (`blokctl blocks list`) before coding auth, billing, notifications, storage, queue, mail, webhooks, or teams from scratch: `@blok/auth`, `@blok/billing`, `@blok/notifications`, `@blok/storage`, `@blok/queue`, `@blok/mail`, `@blok/webhooks`, `@blok/teams`, plus WASI 0.2 `@blok/stripe`.
- **Ask "does this already exist?" before every custom node:** built-in node (`db/query@1`, `db/write@1`, `http/request@1`, `queue/enqueue@1`, `render/template@1`, `data/map@1`), `@blok/*` block, `blokctl node search <words>` / `blokctl catalog search <words>`, a node the project already has. Write a node only when none fits, answer in its contract `"reuse": { "checked": [..], "why": ".." }`, and keep `blokctl doctor --reuse` passing.
- **Verify modular runtimes first** (`blokctl runtime list` / `blokctl runtime add <runtime>`). Respect fail-closed host runtime checks.
- **Keep node contracts closed:** always set `"additionalProperties": false` on `output`, declare every business error in `"errors"`, declare `"effects"`, and bind external secrets via `"connections"` (`blokctl connection add`, read via `ctx.connections`) — never `process.env` or `os.environ`.
- **Every node carries its tests:** keep the `<name>.test.json` that `blokctl new node` writes beside the contract, add a case for each declared error and each effect (`"expect": { "output" | "error" | "sql" }`, fake `"connections"`, SQL `"setup"`), and run `blokctl test` after every node edit.
- **Keep workflows canonical:** include `"$schema": "../.blok/project-workflow.schema.json"`, use `${request.*}` / `${auth.*}` / `${stepName.*}` (never `js/ctx...`), require `"auth": { "mode": "required" }` whenever `${auth.*}` is referenced, and never put external-effect nodes inside `transaction`.
- **Always verify** with `blokctl check`, `blokctl doctor` and `blokctl doctor --reuse` after edits. For full templates, catalogs, and step-by-step workflows, activate the `blok-builder` skill.
- **Reuse whole flows:** a step whose `node` is a workflow id (`workflows/billing/charge@1`) runs that workflow inside the run, durable and compensated with it (ADR 0035); write a repeated flow once instead of copying its steps.
- **Always verify** with `blokctl check` and `blokctl doctor` after edits. For full templates, catalogs, and step-by-step workflows, activate the `blok-builder` skill.
