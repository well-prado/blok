# Connection stores: versions, rotation without a restart, and a read log

CLOUD-21 and BLOK-415, the framework half of BLOK Cloud's ADR 0055 (§2 and §3). Accounts whose
token BLOK renews are in [ADR 0074](adr-0074-connected-accounts.md). Code:
`crates/blok-cli/src/connection_store/`, host migration 28 (`secrets`) in
`crates/blok-store-sql/src/schema.rs`, the `SecretStore::resolve_for_step` port in
`crates/blok-engine/src/ports.rs`.

## Three stores

blok.json picks where `serve`, `dev` and `run` read a step's `ctx.connections` from:

```json
{ "connections": { "store": "db", "cacheSeconds": 60, "readLogDays": 90 } }
```

| `store` | Where values live | Resolution |
|---|---|---|
| `env` (default) | `BLOK_CONNECTIONS_JSON`, `BLOK_CONN_<ALIAS>__<FIELD>`, `.blok/connections.secret.json` | once at boot, as before |
| `db` | `blok_secret_versions` in the app's own database (SQLite or Postgres), sealed under `BLOK_SECRETS_KEY` | per step, through a cache; every resolution logged |
| `cloud` | BLOK Cloud's control plane, fetched with `BLOK_CONNECTIONS_URL` + `BLOK_CONNECTIONS_TOKEN` | per step, through a cache; the control plane logs each fetch |

`env` is unchanged: nothing is resolved per call and nothing new is read.

With `db` or `cloud`, a name the store does not hold comes from the env store: on BLOK Cloud that
is a **pinned** connection (the deploy carries its version in `BLOK_CONNECTIONS_JSON`); a `follow`
one is in the cloud store and only its name is in the deploy.

## Per call, through a cache

The connection layer of the engine resolves each connection a node's contract declares **when the
step starts** (`SecretStore::resolve_for_step`, with the run id and `ctx.stepKey`). The step keeps
that value for all its tries, so a rotation in the middle of a step never mixes two credentials.

Each process keeps one cache per store: a value is reused for `cacheSeconds` (default 60; 0 asks
the store on every step), and dropped at once when:

- the `db` store on Postgres hears `NOTIFY blok_secrets, '<name>'`, which a trigger on
  `blok_secret_versions` sends on every insert and update, from any replica or from
  `blokctl connection rotate` (a lost `LISTEN` connection drops every cached value when it is back);
- this process wrote the change itself.

On SQLite (one host, often another process running `rotate`) the change arrives by age.

When the store cannot be reached, the last value it gave keeps serving (with a warning); with no
value ever fetched, the env copy if there is one, else the step fails with the retryable
`connection_store_unavailable` (a durable run retries it with backoff). A 404 from the cloud store,
or a name with no served version in the db store, is an answer, cached like a value.

## The `db` store

Tables (host migration 28, both databases):

- `blok_secrets (name, created_by, created_at_ms)`
- `blok_secret_versions (name, version, sealed, state, created_by, created_at_ms, retire_at_ms)`,
  `state` one of `active`, `retiring`, `retired`, `destroyed`
- `blok_secret_reads (id, at_ms, name, version, reader, run_id, step, replica, source, prev_hash, hash)`
- `blok_secret_audit (id, at_ms, action, name, version, actor, sealed_hash, prev_hash, hash)`, actions
  `write`, `retiring`, `retire`, `destroy`, `retention`
- `blok_secret_read_cuts (upto_id, anchor_hash, at_ms)`, where the read chain restarts after retention

### Sealing

`BLOK_SECRETS_KEY` is 32 bytes in base64, or `file:<path>` (base64 or 32 raw bytes in the file);
`BLOK_SECRETS_PREVIOUS_KEYS` (comma-separated) opens values sealed under earlier root keys but never
seals. Keys are derived, never stored: `HKDF-SHA256(root, salt = kid, info =
"blok-secrets/v2/<purpose>/-/<epoch>")`, purpose `app-store` for values and `audit-chain` for the
logs' HMAC. A value is `v2:<kid>:<epoch>:<iv>:<ciphertext+tag>`, AES-256-GCM with associated data
`blok_secret_versions/<name>/<version>`: copied into another row or version, it does not open.
`kid` is `k` + the first 8 hex digits of the root key's SHA-256.

The handler workers never see `BLOK_SECRETS_KEY`, `BLOK_SECRETS_PREVIOUS_KEYS` or
`BLOK_CONNECTIONS_TOKEN` (they join the server secrets stripped from every worker's environment).

### What is served

The newest `active` version that (1) has a ciphertext, (2) has the audit `write` that made it,
whose chain hash checks under the key and whose `sealed_hash` is the SHA-256 of that very
ciphertext, and (3) opens with its own associated data. A row inserted by hand (the 2026-12-19
incident) fails (2), or (3) when copied from another row, and is skipped with a warning;
`blokctl connection versions` shows it `NOT SERVED`. A write and its audit rows commit in one
transaction, so a version exists only if the API wrote it.

### Rotation

```bash
blokctl connection rotate stripe --from new-key.json [--grace 24h] [--db <url>] [--by <actor>]
echo '{"apiKey":"sk_live_..."}' | blokctl connection rotate stripe --from -
blokctl connection versions stripe
blokctl connection destroy stripe --version 3
blokctl connection audit [--limit 50]
blokctl connection audit --verify          # non-zero exit when a chain is broken
```

`rotate` writes version n+1 `active` and moves the active one to `retiring` until `now + grace`
(default 24 h): the provider may still accept the old credential, and steps that started before
the rotation finish with it. `serve --workers` retires due versions every hour (`rotate` and
`versions` do it too), audited. `destroy` wipes a non-active version's ciphertext, keeping the row
and its audit; the active version is refused (rotate first). The commands use the database
`migrate` would (`--db`, `DATABASE_URL`, `.blok/dev.sqlite`) and the key `serve` would.

### The read log and the audit

Every **resolution from the store** (a cache miss) appends a read row: connection, version, reader
(`<run id>:<step>`), run id, step, replica (`HOSTNAME`) and `source` (`cache-miss`). Every write
appends an audit row. Both tables are append-only and chained:

- triggers refuse `UPDATE` and `DELETE` (and `TRUNCATE` on Postgres) on `blok_secret_reads`,
  `blok_secret_audit` and `blok_secret_read_cuts`; the only delete allowed is of read rows at or
  below a recorded cut;
- each row's `hash` is HMAC-SHA256 (the `audit-chain` key) over its fields and `prev_hash`, the
  previous row's hash; `prev_hash` is unique, so two replicas racing for the same place cannot both
  land (the loser reads the head again and retries);
- `audit --verify` walks both chains: contiguous ids, each `prev_hash` the hash before, each hash
  recomputed. An edited row, a removed row in the middle and a row written without the key all
  break it.

Retention: `serve --workers` deletes read rows older than `readLogDays` (default 90) every hour,
after recording a cut (`upto_id`, the hash of the last row deleted), and audits it; the chain then
starts from the cut.

## Limits

- The read log records **resolutions, not each use**: a step served from the cache is not logged.
  "Who read it" is exact to within the cache age, per replica.
- The chain detects a removed row in the middle, not a removed tail (the newest rows) when someone
  dropped the triggers and deleted them; nor does it stop someone holding `BLOK_SECRETS_KEY` and
  write access to the database. On Postgres, give the app role `INSERT` and `SELECT` only on the log
  tables (the triggers are the second line, the chain the third).
- SQLite has no `NOTIFY`: another process's rotation arrives within `cacheSeconds`.

## Changing the key

1. Put the new key in `BLOK_SECRETS_KEY` and the old one in `BLOK_SECRETS_PREVIOUS_KEYS`, on every
   replica. Values and log rows written under the old key keep opening and verifying; new ones use
   the new key.
2. `blokctl connection rekey` seals again, under the new key, each version still served and each
   account. It writes to the audit, changes no value, and may run twice.
3. Take the old key out once every replica has the new one. `blokctl connection audit --verify`
   needs the old key for as long as rows written under it are kept, so keep it in the vault you
   keep keys in, not on the servers.

A folder's own `.blok/dev.sqlite` needs no key of yours: without `BLOK_SECRETS_KEY`, `dev`, `run`
and the `connection` commands use the folder's key file in `~/.blok/keys/`, which they make. `serve`
always asks for `BLOK_SECRETS_KEY`.

## When the key is lost

Nobody can read the values again: there is no copy of the key in the database and no second way
in. Keep `BLOK_SECRETS_KEY` in a password manager or a key vault, apart from the database's backup
(a backup with its key beside it is not sealed at all). What a lost key costs is a round of new
credentials, not data:

1. Make a new key (`openssl rand -base64 32`) and set it as `BLOK_SECRETS_KEY` on every replica.
   Steps that need a connection now fail with `missing_connection` or `secrets_key`; durable runs
   wait for you, since none of it is retried blindly.
2. `blokctl connection status` lists the connections: the stored ones are `unreadable`.
3. At each provider, make a new credential and revoke the old one, then write it:
   `blokctl connection rotate <name> --from -`. The newest version is served at once.
4. Connect each account again: `blokctl connection connect <name>`.
5. `blokctl connection audit --verify` fails at the first row written under the lost key: that is
   expected, and the rows stay readable (`connection audit`). Note the date it happened.

If the key may have been *seen* rather than lost, change it as above and then rotate every value:
sealing a value again does not help against somebody who already read it.

## The `cloud` contract

```
GET ${BLOK_CONNECTIONS_URL}/v1/runtime/connections          -> {"connections": [{"name", "version", "fields"}]}
GET ${BLOK_CONNECTIONS_URL}/v1/runtime/connections/<name>   -> {"name", "version", "fields": {..}} | 404 {"error":"not_found"}
Authorization: Bearer ${BLOK_CONNECTIONS_TOKEN}
X-Blok-Reader: <run id>:<step>        (boot for the list)
X-Blok-Replica: <hostname>
```

The list fills the cache at boot; a name is fetched again after `cacheSeconds`. Anything but a 2xx
or a 404 (401, 5xx, a timeout of 5 s) is an outage, handled as above.

Benchmark: [docs/benchmarks/secrets.md](../benchmarks/secrets.md).
