# ADR 0068: A connection from a row

Status: accepted (2026-12-24). Issue: BLOK-323.

## Context

A node gets its secrets from a connection of the project (`connect`), read from the connections file or the environment. An app whose
customers connect their own Slack, Stripe or Google keeps one secret per customer, in a row. No catalog node could take it: the app had
to open the text with `crypto/decrypt@1`, whose output the journal keeps, and pass it to `http/request@1` as an input, which the journal
keeps too.

## Decision

A step may say `"sealed": { "<handle>": { "value", "key", "field"?, "aad"? } }`.

- `value` is a template of a `crypto/encrypt@1` text. `key` names the managed connection that holds the key, with its `kid` and `previous`,
  so key rotation works as it does for `crypto/decrypt@1`.
- The text is the connection's `field`, or, without one, a JSON object of fields.
- The connection layer opens it right before the call, after the journal and on each retry. What the run holds is the encrypted text.
- The opened fields are laid over those `connect` binds on the same handle, so the app's own fields (a client id, a base address) stay in
  one place.
- An empty value fails with `missing_connection`, and one that does not open with `sealed_connection_invalid`. Neither is retried and
  neither shows any of the text.
- `blokctl check` refuses a handle the contract does not have, a `value` that reads nothing, an empty `key` and a `sql` handle.

No contract changes: every node that takes a connection can take one from a row.

## Consequences

- An OAuth token that expires is still the app's to refresh: a workflow gets the new one, encrypts it and writes the row.
- `budgets` count by connection name, and a sealed handle has none. A limit per customer is `limit/check@1`.
- A database per customer stays out: its connections are pools, opened at boot by name (ADR 0032).

## Alternatives

- **An object in `connect`.** One field with two shapes, and every reader of `connect` would have to know both.
- **A secret store by name** (`connect: { "slack": "slack-${team.id}" }`). The rows would leave the database and its transactions,
  backups and deletes.
- **A marked secret as a step output.** The journal would need to hide a value that a replay has to read.
