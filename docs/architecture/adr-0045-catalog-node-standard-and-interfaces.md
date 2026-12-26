# ADR 0045: Catalog node standard and family interfaces

- Status: Accepted
- Date: 2026-12-21
- Scope: `blok-domain` (`family.rs`, `interfaces/interfaces.json`, `NodeContract.implements`),
  `blok-cli` (`commands/family.rs` in `cmd_check`, `project.rs` `providers`, `standard`, project
  `interfaces/`)
- Plane: BLOK-72, BLOK-73 (catalog architecture <https://claude.ai/artifact/R3aufG2dBTYfr5KC2LW3iN>)
- Source: well-prado/blok-catalog `STANDARD.md` and `interfaces/`, whose gate already checks the
  same rules; this ADR moves them into `blokctl check` so every app's own nodes follow them too.

## Context

The catalog holds about 60 connectors. Before the standard each one invented its errors
(`asaas_unreachable`, `stripe_down`, `slack_overloaded` for the same outage), so a workflow could
not handle "the service is down" once for every provider, and an agent could not know what a node
it never saw might answer. And with six e-mail providers, five push and six payment ones, an app
named the vendor in every step: changing providers meant editing workflows.

## Decision

1. **Common error codes.** A node that declares a connection to a service (a provider; a `jwt`, `secret` or `sql` connection only holds a local key and does not count)
   declares only these codes, or codes prefixed with its id's first segment (`asaas/...@1` owns
   `asaas_*`, `google-drive/...` owns `google_drive_*`):

   | code | retryable | meaning |
   | --- | --- | --- |
   | `invalid_input` | no | the service refused a field or format (400, 422) |
   | `unauthorized` | no | the credential is missing, wrong or expired (401) |
   | `forbidden` | no | the credential may not do this (403) |
   | `not_found` | no | the thing asked for does not exist (404) |
   | `conflict` | no | it exists already, or its state does not allow it (409) |
   | `provider_rejected` | no | refused by the service's own rule (card declined) |
   | `quota_exceeded` | no | the plan's limit is spent |
   | `rate_limited` | **yes** | 429 |
   | `upstream_unavailable` | **yes** | 5xx, refused connection, DNS: nothing was done |
   | `timeout` | only with an idempotency key | no answer in time: the effect may have happened |
   | `maybe_sent` | **never** | it went out and nobody can confirm it: the effect may have happened (BLOK-398) |
   | `invalid_signature` | no | a webhook's signature does not match |

   A prefixed code that only renames a common one (`*_unreachable`, `*_rate_limited`,
   `*_timeout`, …) is flagged, and `rate_limited` / `upstream_unavailable` must be in
   `"retryable"`, where `maybe_sent` must never be. A node without connections keeps its business codes as they are,
   and so does a node of an official block for the codes it was released with (ADR 0044).
   `blokctl check` reports these as warnings (`Standard:`); blok.json `"standard": "strict"` makes
   them errors and `"off"` silences them, as `isolation` and `verify` do.

2. **The rest of the standard** is written down here and enforced by the catalog's gate, not the
   core: a connection takes an optional `apiBase` (tests point it at a fake); a file is
   `{ storageKey }` or `contentBase64` with a `maxLength` of at most 5 MB, never a path; a node that
   moves money or sends a message passes `ctx.stepKey` as the idempotency key when the service takes
   one, and otherwise acts only when `ctx.stepStarts == 1` (ADR 0022 addendum), listing in
   `"nothingDone"` the errors after which it may send again.

3. **Family interfaces.** The core ships the catalog's interfaces (`email/send@1`, `sms/send@1`,
   `chat/post@1`, `push/send@1`, `storage/{put,get,delete,presign}@1`, `llm/{chat,embed}@1`,
   `kv/{get,set,incr}@1`, `search/{index,query,delete}@1`, `vector/{upsert,query}@1`,
   `payment/{charge,get,refund,verify-webhook}@1` (`payment/refund@2` asks for an amount or `full: true`), `fiscal/{issue,get,cancel}@1`,
   `identity/{authorize-url,exchange-code}@1`, `captcha/verify@1`, `conversion/send@1`,
   `analytics/track@1`, `error/capture@1`, `esign/{send,status}@1`, `geo/geocode@1`,
   `audio/transcribe@1`, `speech/synthesize@1`), each `{ id, description, input, output, errors }`,
   bundled from `crates/blok-domain/interfaces/interfaces.json`. A project adds or overrides one in
   `interfaces/<family>/<verb>@<major>.json` (the catalog's file format).

4. **`"implements"`.** A contract may say `"implements": "email/send@1"`. `blokctl check` fails when
   the interface is unknown, or when the node does not fit it: its input must take every field the
   interface requires and require no field the interface lacks (a caller of the interface could
   not give it), and its output must require every field the interface's output requires. More
   optional inputs and more outputs are fine.

5. **`"providers"`.** A step may name an interface (`"node": "email/send@1"`). blok.json
   `"providers": { "email/send@1": "resend/send-email@1" }` points every such step at that node
   when the project loads, so `check`, `dev`, `serve` and `run` all see the provider (its errors,
   its connections). A step naming an interface with no provider fails the check with
   `interface_without_provider`, listing the project's nodes that implement it; a provider that is
   not a project node implementing that interface fails it too.

## Consequences

- Changing provider is one line in blok.json. The new provider's connection and errors still have
  to be wired: `check` names a missing connection or an error without an HTTP status, which
  blok.json `defaults.errors` can give once for the common codes.
- Interfaces are versioned like nodes: a breaking change is `@2` beside `@1`.
- Addendum (BLOK-204..206): `blokctl node search` lists a matching interface first, with the
  catalog nodes that implement it under it (an interface no node implements is left out), and
  `--json` gives each node's `implements`; the Studio's node library shows "implements
  email/send@1"; `.blok/project-workflow.schema.json` accepts the interfaces the project provides
  (a blok.json `providers` key or a node's `implements`), so the editor suggests them.
