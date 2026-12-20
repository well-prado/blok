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
- Handlers of the `sql` adapter **never run DDL**. The `memory` adapter keeps its own SQLite file as before.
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
- Sign-in modes are **workflows that compose stdlib nodes** (`otp/code@1`, `otp/totp-*`, `url/sign@1`,
  `url/verify@1`, `limit/check@1`, `crypto/hash@1`, `password/*`) plus small block nodes that own the
  block's tables. Codes, link nonces and API keys are stored only as hashes; every compare is constant
  time; every attempt path is rate limited (`limit/check@1`) and a code/link works once.
- Modes in this version: password (as before), **login by code** (`auth/request-code@1`,
  `auth/verify-code@1`), **magic link** (`auth/magic-link@1` + verify route), **API keys**
  (`auth/api-key-create@1`, `auth/api-key-verify@1`, `auth/api-key-revoke@1`: prefix shown, SHA-256
  stored), **TOTP 2FA** (`auth/totp-enroll@1`, `auth/totp-challenge@1`). Delivery of a code or link
  goes through the `@blok/mail` contract (`mail/send@1`) or whatever node the app wires in the workflow.
- OAuth/OIDC (needs the `identity/*` interfaces of BLOK-73) and passkeys (WebAuthn attestation
  parsing) are follow-ups; both end in `auth/issue-session@1`, so they add workflows, not token code.
- Upgrade from 2.x keeps every user and refresh token: the new migration only adds tables and the
  2.x tables are created `IF NOT EXISTS`.

### 3. `@blok/ledger`: double entry, derived balances

- Tables: `blok_ledger_transactions` (one row per posting, unique `idempotency_key`, a hash of the
  request), `blok_ledger_entries` (signed integer cents per account and currency), `blok_ledger_holds`.
  A balance is `SUM(amount)` of entries, never an editable column.
- `ledger/post@1` accepts entries whose amounts sum to **zero per currency** (refused with
  `unbalanced` otherwise) in one `ctx.sql` list (one transaction). The same idempotency key with the
  same body returns the first transaction; with another body it fails `idempotency_conflict`. An entry
  may require the account not to go below zero (`"floor": 0`), checked in the same transaction by a
  guarded statement with `expect`, so two concurrent posts cannot both overdraw.
- `ledger/hold@1` reserves an amount against the available balance (balance minus open holds),
  `ledger/release@1` releases or captures it (capture posts a transaction), `ledger/balance@1` reads
  balance and available at an instant, `ledger/entries@1` pages a statement.
- Contracts declare ADR 0040 properties (`sum(...) == 0` for every posting), tested with
  `blokctl test --properties`.

### 4. `@blok/audit` and `@blok/flags`

- `@blok/audit`: append-only events, each carrying the SHA-256 of the previous one (per stream), with
  `audit/append@1`, `audit/seal@1`, `audit/verify@1` (proves no row changed, names the first broken
  one), `audit/query@1`. Generalised from HybridPay's ledger chain without payment rules.
- `@blok/flags`: flags in the project database; `flags/evaluate@1` answers per subject with rules and a
  stable percentage (`sha256(flag + ":" + subject)` mod 10000), `flags/set@1`, `flags/list@1`.

## Consequences

- BLOK-58 is fixed for every block, not only auth: no block handler runs DDL on the project database.
- A login recipe ends in `auth/issue-session@1` instead of signing tokens itself; the catalog's login
  recipes should move to it once this ships.
- Blocks now touch `migrations/`, so `blokctl add block` on an app makes it apply new migrations at the
  next `dev`/`serve` boot, like `add recipe` already did.
