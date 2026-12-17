-- 0002_keys.sql: applied once, in its own transaction, by `blokctl migrate up` and when
-- `blokctl serve` or `blokctl dev` boots. Once applied it never changes: the next change
-- goes in a new file (`blokctl migrate new <name>`). Runs on SQLite (dev) and Postgres.


-- The keypair secrets are enveloped with on their way in (lib/envelope.ts): the public half is
-- served at GET /v1/keys/public, the private half is sealed under the root key.
CREATE TABLE cloud_keys (
  kid TEXT PRIMARY KEY,
  public_jwk TEXT NOT NULL,
  private_sealed TEXT NOT NULL,
  created_at TEXT NOT NULL
);
