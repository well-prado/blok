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
- Sign-in modes are opt-in at eject: `blokctl add block @blok/auth --with code,magic-link,api-keys,totp,oidc,social,passkeys`
  (`upgrade block` keeps the features the app already has, so an upgrade adds no route; `memory`
  refuses features). On a block already ejected, `add block --with <feature>` adds that feature's
  files by the same 3-way merge as `upgrade block`, keeping the adapter, the features and the edits
  the app has, with no `--force` (auth 3.1). Each mode is workflows plus small block nodes that own its tables:
  **login by code** (`auth/request-code@1`, `auth/verify-code@1`), **magic link**
  (`auth/magic-link@1`, `auth/magic-link-verify@1`, a POST so mail scanners that prefetch links do not
  spend them), **API keys** (`auth/api-key-create@1`, `auth/api-key-verify@1`, `auth/api-key-revoke@1`:
  prefix shown, SHA-256 stored), **TOTP 2FA** (`auth/totp-enroll@1`, `auth/totp-challenge@1`; once a
  user confirms TOTP every sign-in path, `issue-session` and `verify-credentials@2` included, needs
  `totpCode`, else `totp_required` / `invalid_totp`; `verify-credentials@1` refuses such a user, see
  the BLOK-208 addendum).
- Auth 3.1 (BLOK-161): confirming TOTP answers ten single-use recovery codes (`xxxxx-xxxxx`, only
  `SHA-256(userId:code)` kept in `blok_auth_recovery_codes`), which sign in once in place of
  `totpCode`; `auth/totp-recovery-codes@1` replaces them and `auth/totp-disable@1` turns TOTP off,
  each after a code (`POST /auth/totp/recovery-codes`, `POST /auth/totp/disable`). The secret is kept
  encrypted at rest when the optional `totp-key` connection is bound (AES-256-GCM in
  `crypto/encrypt@1`'s format `<kid>.<base64url>`, aad `blok-auth-totp:<userId>`, old keys in
  `previous`; a plain secret is sealed on its next use). `GET /auth/api-keys` lists the caller's
  keys with `db/query@1` (`queries/auth/api-keys.sql`), never their hashes.
- OpenID Connect (auth 3.1, `--with oidc`): `GET /auth/oidc/start` (`auth/oidc-start@1`) sends the
  browser to the provider of the `oidc` connection (`issuer`, `clientId`, `clientSecret?`,
  `redirectUri`, `scopes?`; endpoints from discovery, or `authorizationEndpoint`, `tokenEndpoint`,
  `jwksUri` for a provider without it) with the authorization code flow, PKCE S256, a state and a
  nonce kept ten minutes in `blok_auth_oidc_states` (only the state's hash). `GET
  /auth/oidc/callback` trades the code (`auth/oidc-exchange@1`, which spends the state once), checks
  the id_token with the built-in `jwt/verify@1` (its new `jwks` input: the provider's public keys,
  issuer and audience = `clientId`), maps it to a user (`auth/oidc-link@1`: the identity linked in
  `blok_auth_identities`, else the user of an e-mail the provider marks verified, else a new
  passwordless user) and ends in `auth/issue-session@1`. A redirect cannot carry a TOTP code, so
  (auth 3.2) a user with TOTP on gets no session there: `auth/mfa-pending@1` answers a pending
  token (five minutes, five tries, single use, bound to the user, SHA-256 kept in
  `blok_auth_mfa_pending`), and `POST /auth/mfa/verify` (`auth/mfa-verify@1`: the token with the
  authenticator or a recovery code; each try spends one, the token is spent before the session
  opens) opens the session `auth/issue-session@1` opens. issue-session keeps its inputs and errors,
  so the workflows that already call it need no new error status. Several
  providers (auth 3.2) sit in the one `oidc` connection under a name (`google.issuer`,
  `google.clientId`, ...; the plain fields are the default): `?provider=google` picks one, the
  state row keeps it so the callback trades with the same one, and an unknown name answers
  `unknown_provider`. One connection rather than one per provider, because a step binds its
  connections statically: a request never chooses which secret a node gets.
- Passkeys (auth 3.3, BLOK-188, `--with passkeys`, WebAuthn Level 2): `auth/passkey-register-options@1`
  and `auth/passkey-register@1` (the signed-in user: `POST /auth/passkeys/register/options`, `POST
  /auth/passkeys/register`), `auth/passkey-login-options@1` and `auth/passkey-verify@1` (`POST
  /auth/passkeys/login/options`, `POST /auth/passkeys/login`), and `GET /auth/passkeys`, `DELETE
  /auth/passkeys/:credentialId` with `db/query@1` / `db/write@1`. The relying party id and origins
  come from `BLOK_PUBLIC_WEBAUTHN_RP_ID`, `BLOK_PUBLIC_WEBAUTHN_ORIGINS` (and
  `BLOK_PUBLIC_WEBAUTHN_RP_NAME`), never from the request. Challenges are 32 random bytes, single
  use, five minutes, only their SHA-256 kept (`blok_auth_webauthn_challenges`; a registration's is
  bound to its user); a sign-in asks for no e-mail and lists no credential (discoverable
  passkeys), so it never says whether an account exists. Attestation is `none`: the statement is
  never trusted, only the COSE key (ES256, EdDSA, RS256 of 2048 bits or more) is kept in
  `blok_auth_passkeys` with the sign count, which must grow (both 0 is an authenticator without a
  counter; anything else is refused as `possible_clone`). CBOR, authenticator data and COSE are
  parsed in `nodes/v1/auth/lib/webauthn.mjs` (part of `auth/lib@1`) on `node:crypto` alone, no
  package. The tables come in a new migration, `blok_auth_3_3.sql`.
  **Second factor:** a passkey sign-in ends like the OpenID Connect callback: `auth/mfa-pending@1`
  holds a user with TOTP on at a pending token for `POST /auth/mfa/verify`, and only a user
  without TOTP gets the session at once. A passkey whose authenticator verified the user (the UV
  flag: PIN or biometrics) is itself two factors, but the block does not require UV: many
  security keys have no PIN and give only user presence, which is one factor (something held), and
  requiring UV would lock those users out. Skipping the hold only when UV is set would make the
  second factor depend on a flag the user's device chooses, so the hold applies to every passkey
  sign-in of a TOTP user; an app that wants passkeys alone to suffice sets
  `requireUserVerification: true` on `auth/passkey-verify@1` and drops the `mfa` step. The hold's
  nodes and `POST /auth/mfa/verify` are shared by the `code`, `magic-link`, `oidc` and `passkeys`
  features (any of them brings them; `upgrade block` counts a feature installed only by a file of
  its own).
- Sign-in codes and magic links hold a TOTP user too (auth 3.4, BLOK-210). Until 3.3 `POST
  /auth/code/verify` and `POST /auth/magic-link/verify` spent the code or link and then failed with
  `totp_required` when no `totpCode` came with it, so the user had to ask for a new code. Now the
  verify step is followed by `auth/mfa-pending@1` (which takes the verified `email` as well as a
  `userId`; an e-mail no user has yet needs no second factor, since `auth/issue-session@1` makes
  that user without TOTP) and the session step runs only when `${mfa.required} == false`: a TOTP
  user gets `totpRequired: true` and a `pendingToken` for `POST /auth/mfa/verify`, every other user
  the session at once with `totpRequired: false`. A request that already carries `totpCode` skips
  the hold and opens the session through `auth/issue-session@1`, which checks the code as before,
  so clients written for 3.3 keep working; `issue-session`'s contract is unchanged. Every sign-in
  path of the block now ends the same way: a first factor, then the hold or the session.
- `auth/oidc-exchange@1` declares properties (auth 3.4, BLOK-209): only a live sign-in's state
  gives an output; the output carries that state's nonce and returnTo; the code goes to the
  provider the state names, as its client. Its test file reaches outputs through the fake HTTP
  service `blokctl test` serves from the file's `"http"` answers (ADR 0040): a token endpoint and
  JWKS on loopback, two providers, live, spent and expired states. That a state is spent at most
  once is a fact across calls, which a property over one call's input and output cannot state; a
  case calls the same state twice and expects `invalid_state` the second time, and the guarded
  `UPDATE ... WHERE used_at IS NULL` is what makes it hold under concurrent callbacks.
- Codes, link tokens and API keys are generated and hashed inside the block nodes (codes salted with
  their row id), not by `otp/code@1` / `url/sign@1`, so the modes need no extra key connection and
  single use is a guarded `UPDATE` with `expect`. Workflows still compose `limit/check@1` (per e-mail
  and per IP), `validate/email@1`, `url/build@1` and `render/template@1`. Token, session and RFC 6238
  code live in one module, `auth/lib@1`, used by verify-credentials, refresh and issue-session.
- Delivery: the block ejects internal workflows `workflows/auth/deliver-code@1` and `deliver-link@1`
  that render `templates/auth/*.txt`; the app adds the step that sends the message (e-mail, SMS) with
  the provider it uses. In dev the code shows in the step journal.
- OpenID Connect, passkeys, sign-in codes and magic links all end in `auth/issue-session@1`
  (behind `auth/mfa-pending@1`), so they add workflows, not token code.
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
- Contracts declare ADR 0040 properties, tested with `blokctl test --properties`. `ledger/post@1`'s
  test file sets `"balance": { "list": "entries", "amount": "amount", "by": "currency" }`, so four
  generated postings in five add up to zero per currency and its properties hold on postings, not
  only on refusals (ledger 1.1.0, BLOK-164).
- Expired holds are ignored when reading; the cron workflow `workflows/ledger/expire-holds@1`
  (every 5 minutes, `db/write@1` on `queries/ledger/expire-holds.sql`) releases them, guarded by
  `status = 'open'` so a release or capture racing with it wins cleanly (ledger 1.1.0).

### 4. `@blok/audit` and `@blok/flags`

- `@blok/audit`: append-only events, each carrying the SHA-256 of the previous one (per stream), with
  `audit/append@1`, `audit/seal@1`, `audit/verify@1` (proves no row changed, names the first broken
  one), `audit/query@1`. Generalised from HybridPay's ledger chain without payment rules. Shared code
  is the module `audit/chain@1` under `lib/audit/`. An append takes the next `seq` with a guarded
  insert and retries on the new head (then `append_conflict`, retryable); the same `ctx.stepKey`
  writes once. Someone who can rewrite both tables can rewrite the chain, so audit 1.1.0 (BLOK-163)
  sends seals out: `--with ship` ejects `audit/ship@1` and a cron workflow that POST each seal to an
  HTTP store (`Idempotency-Key: blok-audit:<stream>:<seq>`) or PUT it to an S3 bucket (Signature V4,
  Object Lock COMPLIANCE for `retainDays`) from the `seal-store` connection, recording `sent_at` and
  sending a refused one again; `audit/verify@1` takes the copies back as anchors. On Postgres the
  migration `blok_audit_append_only.postgres.sql` revokes `UPDATE, DELETE, TRUNCATE` on
  `blok_audit_events` from `PUBLIC` and the app's own role (a superuser bypasses it: run the app as a
  role of its own).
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

## Addendum: a block node's contract never gains an error (BLOK-208)

Auth 3 added `totp_required` and `invalid_totp` to `auth/verify-credentials@1`. The block's own
workflows mapped them, but an app's own workflows call block nodes too (a blueprint's `signup`), and
`blokctl upgrade` never edits those: on a beta.9 app the upgrade left `blokctl check` failing.

- A node id names a contract the app's workflows were checked against. Within one id a block
  release may drop an error, never add one: a node that must fail in a new way ships as the next
  version (`@2` in `nodes/v2/<group>/<name>/`) next to the old one, and the block's workflows move
  to it. `crates/blok-registry/blocks/released-errors.json` records every block node's errors, and
  the `released_contracts` test fails when a contract has one that is not there.
- `auth/verify-credentials@1` keeps the one error it was released with, `invalid_credentials`,
  and has no `totpCode`. Without a way to say "this user needs a code", it refuses a user who
  turned TOTP on (`invalid_credentials`), so no route on `@1` signs such a user in with the
  password alone. `auth/verify-credentials@2` is the same check plus the second factor; the
  password code is in `auth/lib@1` (`checkCredentials`), shared by both. The block's
  `POST /auth/login` and a blueprint's sign-in page use `@2`; a blueprint's sign-up keeps `@1`
  (a new user has no second factor). The `memory` adapter has no TOTP and keeps `@1`.
- `blokctl upgrade` checks the result too (ADR 0033, BLOK-208 addendum).

## Addendum: users per tenant (BLOK-317)

An app that serves many resellers, each on its own site, needs the same e-mail to be a different account in
each. `@blok/auth` had one account per e-mail in the whole app.

- **It is a feature, `--with tenants`, not a new default.** An app that does not ask for it gets no migration
  and no change to a contract or a route. The handlers are shared: what differs is one module,
  `nodes/v1/auth/lib/tenancy.mjs`, which adds the tenant to each query or adds nothing.
- **A feature may now replace files, not only add them** (`BlockTemplate.feature_files`): the contracts and
  workflows of `blocks/auth/tenants/` are the block's own with the tenant added, and the `auth_tenants` test
  fails when one changes without the other.
- **Forgetting the tenant fails.** `tenantId` is a required input of every node that looks a user up by
  something the caller sent, so `blokctl check` refuses a workflow without it. The block's routes read it from
  the site called, through the access rules of ADR 0060, and never from the caller's input.
- **Everyone the app had goes to the tenant `main`.** SQLite cannot drop a `UNIQUE`, so there the two tables are
  made again; the migration stops, with nothing changed, when the app added something to them it would lose.
- **Not with `provider`:** its tokens do not say the tenant, so an app that goes by the e-mail would take one
  tenant's user for another's.

Turned down: the tenant inside the e-mail (`shop-a/ana@example.com`), which works with no change to the block but puts the
prefix in tokens, templates and searches; and one database per tenant, which costs a connection pool each.
