-- @blok/ledger 1.0.0 (ADR 0044 §3): a double-entry ledger in the project database, portable to
-- SQLite and Postgres. A balance is the SUM of an account's entries, never a column: correct a
-- posting with another posting, never by editing or deleting a row. Times are ISO-8601 UTC text
-- ("2026-12-20T10:00:00.000Z"), written by the handlers, so they compare as text on both databases.

-- One row per posting. The idempotency key is unique: the same key never posts twice.
CREATE TABLE IF NOT EXISTS blok_ledger_transactions (
  id              TEXT PRIMARY KEY,
  idempotency_key TEXT NOT NULL UNIQUE,
  request_hash    TEXT NOT NULL,          -- SHA-256 of the canonical request (entries, metadata)
  metadata        TEXT,                   -- JSON text
  created_at      TEXT NOT NULL
);

-- The lines of a posting: signed integer minor units (cents), summing to zero per currency.
CREATE TABLE IF NOT EXISTS blok_ledger_entries (
  transaction_id TEXT NOT NULL REFERENCES blok_ledger_transactions (id),
  line           INTEGER NOT NULL,
  account        TEXT NOT NULL,
  currency       TEXT NOT NULL,
  amount         BIGINT NOT NULL CHECK (amount <> 0),
  created_at     TEXT NOT NULL,
  PRIMARY KEY (transaction_id, line)
);
CREATE INDEX IF NOT EXISTS blok_ledger_entries_account
  ON blok_ledger_entries (account, currency, created_at);

-- One row per account and currency a posting or hold ever touched. It holds no balance: every
-- write on the account updates it first, so writes on one account take turns and a guard that
-- reads the account's entries and holds sees every write committed before it.
CREATE TABLE IF NOT EXISTS blok_ledger_accounts (
  account  TEXT NOT NULL,
  currency TEXT NOT NULL,
  writes   BIGINT NOT NULL DEFAULT 0,
  PRIMARY KEY (account, currency)
);

-- Money reserved on an account: open holds count against its available balance until they are
-- released, captured (a posting to another account) or expire. A hold settles once.
CREATE TABLE IF NOT EXISTS blok_ledger_holds (
  id              TEXT PRIMARY KEY,
  idempotency_key TEXT NOT NULL UNIQUE,
  request_hash    TEXT NOT NULL,
  account         TEXT NOT NULL,
  currency        TEXT NOT NULL,
  amount          BIGINT NOT NULL CHECK (amount > 0),
  status          TEXT NOT NULL CHECK (status IN ('open', 'released', 'captured')),
  expires_at      TEXT,                   -- NULL: until released or captured
  metadata        TEXT,
  created_at      TEXT NOT NULL,
  settled_at      TEXT,
  captured_amount BIGINT,
  capture_account TEXT,
  transaction_id  TEXT REFERENCES blok_ledger_transactions (id)
);
CREATE INDEX IF NOT EXISTS blok_ledger_holds_account
  ON blok_ledger_holds (account, currency, status);
