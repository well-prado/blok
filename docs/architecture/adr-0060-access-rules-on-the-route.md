# ADR 0060: Access rules named on the route

Status: accepted (2026-12-24). Issue: BLOK-268. Builds on ADR 0030 (JWT and `auth`) and ADR 0041 (workflow
verification).

## Context

`trigger.auth` says who is calling: signed in or not, with which roles and scopes in the token. Most apps ask a second
question, whose answer is in their own tables: may this person use *this* project? BLOK had no place for it, so each
workflow began with a step that asked. In our port of Plane that is 335 steps out of 1,035, in eight variations.

The repetition was the smaller problem. A workflow without the step looks like any other, so nothing told a route
that needs no check from one where somebody forgot it.

## Decision

### Rules have names, in blok.json

```json
"access": {
  "project": { "node": "plane/access@1", "inputs": { "actorId": "${auth.subject}", "projectId": "${request.params.project_id}" } },
  "own": { "open": "Reads and writes only the caller's own rows, by ${auth.subject}." }
}
```

A node decides by failing with one of its errors. A query cannot fail with a code of its own, so a rule may also carry
`allow`, a condition over the answer (`"allow": "${access.rows.0.admin} == true"`): when it does not hold, the run fails
with `forbidden`, 403 unless mapped. With that, most rules need no node of the app's own.

A rule is a node with its inputs, or `open` with the reason no check is needed. A node that is a rule only reads, as an
`auth.verify` does, and binds no required connection.

### A route picks one, by name

`"auth": { "mode": "required", "access": "project" }`, on an http trigger or an MCP tool. There is no way to change a
rule's inputs from the route: a variation is another rule, with its own name.

### The rule becomes the first step

Loading the project puts the rule in front of the workflow's steps, named `access` (and the `fail` of its `allow` after it), and removes the name from the
trigger. The result is the same workflow somebody would have written by hand. So nothing after loading had to change:
the checker follows its types, `${access.role}` reads what it returned, its errors map to statuses, a trace shows it, and
a durable run that started before the change finds the same steps.

### It fails closed

| What happens | Result |
|---|---|
| A project with rules has a route or tool that names none | does not load: `check`, `test`, `dev` and `serve` refuse it, and name every such route |
| A route names a rule that does not exist | does not load |
| A rule's node is unknown, or has an effect other than a read | does not load |
| `blok.json` is there and does not parse | no workflow loads |
| A program embeds the engine and passes a workflow whose name was never resolved | the checker refuses it, so no engine is built |
| A rule reads `${request.params.x}` and the route has no `:x` | `blokctl check` says so |
| A route has the rule and a cron, queue or stream trigger | refused: there is no caller to check |

A project with no rules loads as before.

## Alternatives

- **Middleware before the run.** It would not be in the journal or the trace, and its answer would need another way into
  the steps.
- **A default rule for routes that name none.** A route with the wrong rule by accident is what we want to avoid, and a
  default hides which one applies.
- **`"access": false` for a route with no check.** It says nothing about why. An `open` rule says it once.

## Consequences

- `doctor --reuse` counts a rule once, where it is written, not in each workflow that names it. The node still runs on every
  request, so this measures repetition in the source, not work done.
- **A blokctl older than this release ignores `auth.access`**, as it does any field it does not know. Move the image that
  serves the app to this release before the workflows drop their steps.
- An ejected block's routes name no rule, so `blokctl add block` and `add recipe` in a project with rules write nothing until
  `--access <rule>` says which one those routes take (BLOK-411). It is an edit of the app's, so an upgrade keeps it.
- A TypeScript or Rust workflow can name a rule, but cannot read `${access.*}`: nothing in its source declares it.
