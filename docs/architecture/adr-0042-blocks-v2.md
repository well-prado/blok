# ADR 0042: Blocks v2 (own migrations, sessions for verified users, ledger, audit, flags)

- Status: Accepted (2026-12-20)
- Issues: BLOK-58, BLOK-81, BLOK-82, BLOK-83, BLOK-84 (Plane, project BLOK)
- Builds on: ADR 0020 (block SQL on the host database), ADR 0027 (transaction block), ADR 0029 (app
  migrations), ADR 0030 (JWT), ADR 0040 (node properties)

## Context

The official blocks eject editable nodes and workflows into an app (Layer 2). Three problems showed up
once real apps used them:

1. **Tables from handlers.** Each `sql` handler runs `CREATE TABLE IF NOT EXISTS` once per worker. Inside a
   step's transaction on Postgres a refused first login rolls the DDL back while the worker remembers the
   schema as ready, so every later login fails (BLOK-58). Apps (Blok Forge) worked around it with their
   own migration.
2. **No session for an identity checked elsewhere.** `@blok/auth` 2.4 only opens a session after a
   password check. Login by code, magic link, OAuth and the catalog's login recipes had to build the JWT
   and the refresh-token row by hand, duplicating the token format and its rotation rules.
3. **Money, audit and flags written per app.** HybridPay wrote a double-entry ledger, a hash-chained
   audit log and its own API keys; every SaaS rewrites feature flags.

## Decision

### 1. A block's tables are migrations it ejects

- A block ships its schema as **unnumbered** files `migrations/<name>.sql` (names start with `blok_`,
  e.g. `migrations/blok_auth.sql`). At `blokctl add block` each one takes the next free number after the
  app's own migrations (`migrations/0005_blok_auth.sql`), in the block's order. At `upgrade block` a file
  whose name the project already has under any number keeps that file and is **never rewritten** (it may
  be applied; ADR 0029 refuses a changed checksum); a new name is added with the next number. `remove
  block` leaves migrations in place: the tables and the migration history stay.
- A schema change in a later block version is a **new** migration file (`blok_auth_3.sql`), never an
  edit of a shipped one.
- Block migrations use `CREATE TABLE IF NOT EXISTS` / `CREATE INDEX IF NOT EXISTS`, portable SQLite and
  Postgres types (`TEXT`, `BIGINT`, `INTEGER`), so an app whose tables a 2.x handler already created
  upgrades without losing a row.
- Handlers of the `sql` adapter **never run DDL**. The `memory` adapter keeps its own SQLite file as before
  and ejects no migration (an adapter override with empty content leaves the file out).
- `blokctl run` applies pending migrations before it runs, as `dev` and `serve` do.
- `@blok/queue` has no table of its own (it writes the host's `blok_dispatch`), so it ships none.
- Block sources live as real files under `crates/blok-registry/blocks/<slug>/` (the tree the app gets),
  embedded with `include_str!`, so they are reviewed and diffed as files, not as Rust strings.

### 2. `@blok/auth` 3: one node opens a session, modes are workflows

- **`auth/issue-session@1`** opens a session for a subject the workflow has already verified: input
  `{ "userId"?: string, "email"?: string, "createIfMissing"?: boolean }`, output the same
  `{ userId, token, expiresIn, refreshToken }` as `auth/verify-credentials@1`. It is the only place that
  signs access tokens and writes `blok_auth_refresh_tokens` at sign-in; `verify-credentials` checks the
  password and then opens the session the same way. A user created this way has no password
  (`password_hash` = `!`, which no password verifies). It never decides *whether* the caller may sign
  in: the step before it does (a code, a link, a provider, a passkey). It is not a route by itself, and
  `blokctl check` users should see it only behind such a step.
- Sign-in modes are opt-in at eject: `blokctl add block @blok/auth --with code,magic-link,api-keys,totp`
  (`upgrade block` keeps the features the app already has, so an upgrade adds no route; `memory`
  refuses features). Each mode is workflows plus small block nodes that own its tables:
  **login by code** (`auth/request-code@1`, `auth/verify-code@1`), **magic link**
  (`auth/magic-link@1`, `auth/magic-link-verify@1`, a POST so mail scanners that prefetch links do not
  spend them), **API keys** (`auth/api-key-create@1`, `auth/api-key-verify@1`, `auth/api-key-revoke@1`:
  prefix shown, SHA-256 stored), **TOTP 2FA** (`auth/totp-enroll@1`, `auth/totp-challenge@1`; once a
  user confirms TOTP every sign-in path, `issue-session` included, needs `totpCode`, else
  `totp_required` / `invalid_totp`).
- Codes, link tokens and API keys are generated and hashed inside the block nodes (codes salted with
  their row id), not by `otp/code@1` / `url/sign@1`, so the modes need no extra key connection and
  single use is a guarded `UPDATE` with `expect`. Workflows still compose `limit/check@1` (per e-mail
  and per IP), `validate/email@1`, `url/build@1` and `render/template@1`. Token, session and RFC 6238
  code live in one module, `auth/lib@1`, used by verify-credentials, refresh and issue-session.
- Delivery: the block ejects internal workflows `workflows/auth/deliver-code@1` and `deliver-link@1`
  that render `templates/auth/*.txt`; the app adds the step that sends the message (e-mail, SMS) with
  the provider it uses. In dev the code shows in the step journal.
- OAuth/OIDC (needs the `identity/*` interfaces of BLOK-73) and passkeys (WebAuthn attestation
  parsing) are follow-ups; both end in `auth/issue-session@1`, so they add workflows, not token code.
- Upgrade from 2.x keeps every user and refresh token: the new migration only adds tables and the
  2.x tables are created `IF NOT EXISTS`.

### 3. `@blok/ledger`: double entry, derived balances

- Tables: `blok_ledger_transactions` (one row per posting, unique `idempotency_key`, a hash of the
  request), `blok_ledger_entries` (signed integer cents per account and currency), `blok_ledger_holds`,
  and `blok_ledger_accounts`, which holds no balance: each write first updates the row of every
  account it touches (in sorted order), so on Postgres READ COMMITTED two postings to one account take
  turns and the floor guard sees the earlier one. A balance is `SUM(amount)` of entries, never an
  editable column.
- `ledger/post@1` accepts entries whose amounts sum to **zero per currency** (refused with
  `unbalanced` otherwise) in one `ctx.sql` list (one transaction). The same idempotency key with the
  same body returns the first transaction; with another body it fails `idempotency_conflict`. An entry
  may require the account not to go below zero (`"floor": 0`), checked in the same transaction by a
  guarded statement with `expect`, so two concurrent posts cannot both overdraw. A floor is checked
  against the *available* balance (entries minus open, unexpired holds); capturing a hold skips it,
  since the money was reserved. Without `idempotencyKey` the key is `ctx.stepKey`.
- `ledger/hold@1` reserves an amount against the available balance (balance minus open holds),
  `ledger/release@1` releases or captures it (capture posts a transaction), `ledger/balance@1` reads
  balance and available at an instant, `ledger/entries@1` pages a statement.
- Contracts declare ADR 0040 properties, tested with `blokctl test --properties`. The generator
  cannot yet build balanced lines in one currency, so on `ledger/post@1` they mostly prove refusals;
  the balanced cases are in its test file.
- Expired holds stay `open` in the table and are ignored when reading; there is no sweep.

### 4. `@blok/audit` and `@blok/flags`

- `@blok/audit`: append-only events, each carrying the SHA-256 of the previous one (per stream), with
  `audit/append@1`, `audit/seal@1`, `audit/verify@1` (proves no row changed, names the first broken
  one), `audit/query@1`. Generalised from HybridPay's ledger chain without payment rules. Shared code
  is the module `audit/chain@1` under `lib/audit/`. An append takes the next `seq` with a guarded
  insert and retries on the new head (then `append_conflict`, retryable); the same `ctx.stepKey`
  writes once. Seals stay in the database for now: someone who can rewrite both tables can rewrite the
  chain, so shipping seals out (object store, `http/request@1`) is a follow-up, as is `REVOKE UPDATE,
  DELETE` on Postgres.
- `@blok/flags`: flags in the project database; `flags/evaluate@1` answers per subject with rules and a
  stable percentage (`sha256(flag + ":" + subject)` mod 10000, rollout kept in hundredths of a percent),
  `flags/set@1`, `flags/list@1`. An unknown flag fails `not_found` unless the step passes `fallback`.

## Consequences

- BLOK-58 is fixed for every block, not only auth: no block handler runs DDL on the project database.
- A login recipe ends in `auth/issue-session@1` instead of signing tokens itself; the catalog's login
  recipes should move to it once this ships.
- Blocks now touch `migrations/`, so `blokctl add block` on an app makes it apply new migrations at the
  next `dev`/`serve` boot, like `add recipe` already did.
