# ADR 0044: Blocks v2 (own migrations, sessions for verified users, ledger, audit, flags)

- Status: Accepted (2026-12-20)
- Renumbered from 0042 on 2026-12-21: 0042 is third-party packages per language (#1177).
- Issues: BLOK-58, BLOK-81, BLOK-82, BLOK-83, BLOK-84, BLOK-85 (Plane, project BLOK)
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
- Sign-in modes are opt-in at eject: `blokctl add block @blok/auth --with code,magic-link,api-keys,totp,oauth,passkeys`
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
- **Sign-in with a provider** (`--with oauth`, @blok/auth 3.1): `auth/oauth-start@1`,
  `auth/oauth-exchange@1`, `auth/oauth-link@1` behind `GET /auth/oauth/start` and
  `POST /auth/oauth/callback`, for any OpenID Connect provider (issuer discovery) or plain OAuth 2
  provider (userinfo, GitHub's verified e-mail list) named by the `oidc` connection (the catalog oidc
  connector's fields plus `redirectUri`; presets `google`, `github`). Authorization code with PKCE
  S256; the state, a per-browser flow token (HttpOnly `blok_oauth` cookie, 10 minutes, path
  `/auth/oauth`) and the nonce are kept only as SHA-256 in `blok_auth_oauth_flows`, spent once; the
  PKCE verifier and nonce are derived from flow token and state, never stored, so neither a database
  read nor a leaked callback URL finishes a sign-in, and a callback from another browser (login
  CSRF) is `invalid_state`. With `openid` the id_token is required and checked (RS256/ES256 by the
  provider's JWKS, refetched once for an unknown `kid`; iss, aud, azp, exp, iat, nonce). An account
  links by `(provider, subject)` in `blok_auth_identities`, else by e-mail only when the provider
  verified it (`trustEmail: "false"` turns that off); otherwise `email_not_verified`. The callback is a
  POST from the app's page at `redirectUri` (as a magic link's page posts its token), so the app
  decides how to keep the session. The exchange node is the swap point for BLOK-73's
  `identity/exchange-code`: anything answering `{provider, subject, email, emailVerified}` feeds
  `oauth-link`. Its token request is declared `network.read`: it changes nothing the app could undo.
- **Passkeys** (`--with passkeys`, WebAuthn Level 2): `auth/passkey-register-options@1`,
  `auth/passkey-register@1`, `auth/passkey-login-options@1`, `auth/passkey-verify@1`, routes under
  `/auth/passkeys` (register for the signed-in user, sign in, list, delete with `db/query@1` /
  `db/write@1`). A CBOR decoder (definite lengths only), the authenticator-data parser and COSE keys
  (ES256, EdDSA, RS256 of 2048 bits or more) live in `auth/lib@1` (`webauthn.mjs`) on `node:crypto`
  alone. Attestation is conveyance `none`: any format is accepted and its statement never trusted.
  Challenges are single use, 5 minutes, stored hashed (a registration's bound to its user). Checks:
  clientData type, challenge, origin (one of `BLOK_PUBLIC_WEBAUTHN_ORIGINS`), no `crossOrigin`,
  rpIdHash of `BLOK_PUBLIC_WEBAUTHN_RP_ID` (both from configuration, never the request), user
  present (verified when a step asks), the signature over `authenticatorData || SHA-256(clientDataJSON)`,
  `userHandle` and a growing sign count (both 0 is a counter-less authenticator; else
  `possible_clone`). Sign-in asks for no e-mail (discoverable credentials), so it never says whether an
  account exists. Node tests use the WebAuthn vectors of SimpleWebAuthn plus generated RS256/EdDSA ones.
- `--with api-keys` also lists the user's keys (`GET /auth/api-keys`, `db/query@1`).
- Tables of 3.1 come in a new migration, `blok_auth_4.sql`.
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
- Expired holds are ignored when reading. **1.1.0 (BLOK-164)** adds `ledger/expire-holds@1` and the
  cron workflow `ledger/expire-holds` (every 5 minutes, 500 a run): one guarded `UPDATE ...
  RETURNING` marks each open hold whose `expires_at` passed as `released` with `release_reason`
  `'expired'` (a column of the new migration `blok_ledger_2.sql`; the 1.0 `status` CHECK stays) and
  `settled_at = expires_at`, the instant it stopped counting, so `ledger/balance@1` at any instant
  answers the same before and after the sweep and no money moves. It changes a hold only while it is
  still open and expired, so a rerun or two replicas free each hold once, and against
  `ledger/release@1` one of the two wins the row: a release after the sweep answers it as a replay,
  a capture fails `hold_expired` as before the sweep. The sweep takes no turn on
  `blok_ledger_accounts`: freeing an expired hold changes no available balance.
- `blokctl doctor --reuse` tagged post/hold/release `builtin_queue` because their SQL contains
  `INSERT INTO blok_`; the queue sign is now the queue's table, `blok_dispatch`, only.

### 4. `@blok/audit` and `@blok/flags`

- `@blok/audit`: append-only events, each carrying the SHA-256 of the previous one (per stream), with
  `audit/append@1`, `audit/seal@1`, `audit/verify@1` (proves no row changed, names the first broken
  one), `audit/query@1`. Generalised from HybridPay's ledger chain without payment rules. Shared code
  is the module `audit/chain@1` under `lib/audit/`. An append takes the next `seq` with a guarded
  insert and retries on the new head (then `append_conflict`, retryable); the same `ctx.stepKey`
  writes once.
- **Seals leave the database (1.1.0, BLOK-163).** Someone who can rewrite both tables can rewrite the
  chain and its seals so that they agree. The cron workflow `audit/seal` now runs `audit/anchor@1`
  after `audit/seal@1`: each seal no anchor accepted yet, oldest first, is POSTed as
  `{"hash","sealedAt","seq","stream"}` to the `url` of the connection `audit-anchor` (optional
  `token` as a bearer, optional `secret` signs the body: `X-Blok-Signature: sha256=<HMAC>`), with
  `Idempotency-Key: blok-audit:<stream>:<seq>`, and a 2xx is recorded in `blok_audit_anchors` (new
  migration `blok_audit_2.sql`). The anchor is what the app trusts and the database's operator cannot
  write: as HybridPay's ledger head (`ops/ledger-head-bucket`), a small receiver that puts each seal
  in an object store under a COMPLIANCE retention lock, or a log service. No answer, 408, 429 or 5xx
  fails the step `anchor_unreachable` (retryable; resent under the same key), another 4xx
  `anchor_refused`; without the connection nothing is sent (`configured: false`). It is a block node,
  not `http/request@1`, because the url of such a receiver is itself a secret (pre-signed, tokened)
  and `http/request@1` takes its url as a step input the journal keeps. `audit/verify@1` takes the
  anchors back (`anchors`, `sealedAt` allowed so the stored body is pasted as is; `POST
  /audit/verify`, admins), reports a seal the anchor holds with another hash as `seal_mismatch` and
  one past the end as `truncated`, and counts `unanchored` seals. `blok_audit_anchors` only says what
  was sent; the proof is the anchor's copy.
- **Append-only on Postgres.** Block migrations run on SQLite and Postgres alike, so the block ejects
  `ops/audit/append-only.postgres.sql` outside `migrations/` and never applies it: triggers that
  refuse `UPDATE`, `DELETE` and `TRUNCATE` on `blok_audit_events` and `blok_audit_seals` for every
  role (the block only inserts there; seals `ON CONFLICT DO NOTHING`). An app on Postgres everywhere
  (`dev --db`, `test --db`) copies it into a migration of its own; any other runs it once with the
  tool that creates its production database. It does not stop the tables' owner, who can drop the
  triggers: run `serve` as a role that does not own them and `REVOKE UPDATE, DELETE, TRUNCATE` from
  it (the file says how). Only the anchors catch whoever owns the database.
- `@blok/flags`: flags in the project database; `flags/evaluate@1` answers per subject with rules and a
  stable percentage (`sha256(flag + ":" + subject)` mod 10000, rollout kept in hundredths of a percent),
  `flags/set@1`, `flags/list@1`. An unknown flag fails `not_found` unless the step passes `fallback`.

### 5. `@blok/privacy`: data-subject rights from a privacy map

- **The privacy map is a table the app fills with its own migrations**, `blok_privacy_map`
  (`table_name`, `subject_column`, `subject_key`, `action` = `delete` | `anonymize` | `keep`,
  `anonymize_json`, `export_columns_json`, `position`). BLOK-85 asked for the map in `blok.json`, but
  a node cannot read `blok.json` at run time, and a file the block ejects would be overwritten or
  3-way merged by `upgrade block`. A migration is versioned with the schema it describes: the
  migration that renames a column updates its map row in the same file, and every environment gets
  the same map at boot. No route writes the map, so a request never names a table or a column.
- `privacy/export@1` (`db.read`) and `privacy/erase@1` load the whole map through the module
  `privacy/map@1` and refuse it all (`map_invalid`) if one row is wrong: identifiers must match
  `^[a-z_][a-z0-9_]{0,62}$` and are double-quoted, the action must be known, an `anonymize` must set
  the subject column to `"$pseudonym"` (`erased_<random hex>`, one per erasure, never derived from
  the subject) or null, and the map may not name `blok_privacy_map`, `blok_privacy_requests`,
  `blok_audit_*` or `blok_ledger_*` (append-only or hash-chained rows). A table or column the
  database lacks is `map_invalid` too. Values (the subject, identifiers such as an e-mail matched by
  `subject_key`, replacements) are always bound parameters.
- **Erase is one transaction and idempotent.** It counts the subject's rows per map row, then runs
  the receipt `INSERT` and every `DELETE`/`UPDATE` in one `ctx.sql` list, each with `expect` equal
  to its count, so the receipt (`blok_privacy_requests.summary_json`) states exactly what changed;
  a row added or removed in between rolls it back and it counts again (then `erase_conflict`,
  retryable). Once erased the map matches nothing (rows deleted, or unlinked by the anonymization),
  so a second erasure changes nothing; the same `ctx.stepKey` answers its first receipt.
- **Provable through `@blok/audit`.** The erase and export workflows append `privacy.erased` /
  `privacy.exported` to the `privacy` stream with `audit/append@1`, naming the subject only by its
  SHA-256 (`subjectHash`), never in clear: the audit trail is append-only and must outlive the
  erasure. A block has no dependency field yet: `blokctl add block` prints `Needs @blok/audit` for
  any official block whose nodes the ejected workflows call and the app lacks, and `blokctl check`
  fails on the missing node until it is added.
- Consents (`blok_privacy_consents`) are insert-only: a revocation is a new row, the latest per
  subject and purpose is the state. The migration maps that table itself (`delete`); an app that
  must keep consent proofs after an erasure sets it to `keep` in its own migration.

### 6. `@blok/notifications` 4: channels by preference, delivery wired by the app (BLOK-86)

- Tables in a second migration, `blok_notifications_2.sql` (the 3.x `blok_notifications` and
  `notifications/dispatch@1` with `POST /notifications/send` stay as they were):
  `blok_notification_messages` (one per notification; `in_app` puts it in the inbox, `read_at`),
  `blok_notification_deliveries` (one per channel: `delivered`, `pending`, `opted_out`,
  `no_address`, `not_requested`, then `sent`/`failed` with the provider id or error and attempts)
  and `blok_notification_preferences` (user or `*` for the app, type or `*` for every type,
  channel, enabled).
- `notifications/send@1` decides every channel (in-app, e-mail, SMS, push, chat) from the most
  specific choice: the user's for the type, the user's for every type, the app's for the type, the
  app's for every type, then the block's (in-app and e-mail on; SMS, push and chat opt-in). The
  resolution lives in the module `notifications/lib@1`, which `notifications/preferences@1` uses
  too, so what a user sees in their preferences is what send does. It writes the notification and
  all five delivery rows in one transaction; the same idempotency key (by default `ctx.stepKey`)
  answers the first notification. Addresses come in `to` from the app's own steps: the block
  stores no contact data.
- **Delivery is the app's.** The BLOK-73 interfaces (`email/send@1` resolved by blok.json
  `providers`) are not in the core yet, so, like `@blok/auth`'s deliver-code, `notify@1` calls
  `workflows/notifications/deliver-<channel>@1` for each `pending` channel; as ejected it renders
  `templates/notifications/<channel>.txt`, and the app adds the step that sends it (@blok/mail, a
  catalog connector, `http/request@1`) and `notifications/record-delivery@1`. Once interfaces
  ship, each deliver workflow's send step becomes the interface id and the app only picks a
  provider. In-app needs no provider: send@1 delivers it and `notifications/inbox@1` pages and marks
  it read, always scoped to the caller.
- `memory` keeps the 3.x dispatcher only.

## Consequences

- BLOK-58 is fixed for every block, not only auth: no block handler runs DDL on the project database.
- A login recipe ends in `auth/issue-session@1` instead of signing tokens itself; the catalog's login
  recipes should move to it once this ships.
- Blocks now touch `migrations/`, so `blokctl add block` on an app makes it apply new migrations at the
  next `dev`/`serve` boot, like `add recipe` already did.
