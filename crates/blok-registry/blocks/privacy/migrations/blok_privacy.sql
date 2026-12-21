-- @blok/privacy 1.0.0 (ADR 0044, BLOK-85): LGPD/GDPR data-subject rights.
--
-- blok_privacy_consents: every consent decision (granted or revoked) a subject made, one row per
-- decision, never updated: the latest row per (subject, purpose) is the current state, the rows
-- before it are the history.
CREATE TABLE IF NOT EXISTS blok_privacy_consents (
  id TEXT PRIMARY KEY,
  subject TEXT NOT NULL,
  purpose TEXT NOT NULL,
  terms_version TEXT NOT NULL,
  granted INTEGER NOT NULL,
  source TEXT,
  at TEXT NOT NULL,
  step_key TEXT
);
CREATE INDEX IF NOT EXISTS blok_privacy_consents_subject ON blok_privacy_consents (subject, purpose, at);
CREATE UNIQUE INDEX IF NOT EXISTS blok_privacy_consents_step_key ON blok_privacy_consents (step_key);

-- blok_privacy_map: the app's privacy map, which tables hold a subject's personal data and what an
-- erasure does to them. privacy/export@1 and privacy/erase@1 read it; no route writes it. The app
-- fills it with a migration of its own (`blokctl migrate new privacy_map`), next to the migration
-- that creates the table, so a renamed table or column changes its map row in the same file:
--
--   INSERT INTO blok_privacy_map (table_name, subject_column, action, position)
--     VALUES ('addresses', 'user_id', 'delete', 10);
--   INSERT INTO blok_privacy_map (table_name, subject_column, action, anonymize_json, position)
--     VALUES ('orders', 'user_id', 'anonymize', '{"user_id":"$pseudonym","ship_to":null}', 20);
--   INSERT INTO blok_privacy_map (table_name, subject_column, subject_key, action, export_columns_json)
--     VALUES ('newsletter', 'email', 'email', 'delete', '["email","subscribed_at"]');
--   UPDATE blok_privacy_map SET action = 'keep' WHERE table_name = 'blok_privacy_consents';
--
-- table_name, subject_column: lowercase SQL identifiers ([a-z_][a-z0-9_]*), quoted by the nodes;
--   the rows whose subject_column equals the subject's identifier are the subject's.
-- subject_key: which identifier of the subject the column holds: 'subject' (the id the request
--   names) or a key of the identifiers the step passes ('email').
-- action: 'delete' (the rows go), 'anonymize' (anonymize_json sets columns, and must set
--   subject_column to "$pseudonym" or null so the rows no longer point at the subject) or 'keep'
--   (a legal hold: exported, counted, left as they are).
-- anonymize_json: {"column": replacement}; a replacement is null, a string, a number, a boolean or
--   "$pseudonym" (erased_<random hex>, one per erasure, never derived from the subject).
-- export_columns_json: the columns an export shows (["id","total"]); null exports every column.
-- position: order of the statements; put a table that references another before it, so a delete
--   never breaks a foreign key.
CREATE TABLE IF NOT EXISTS blok_privacy_map (
  table_name TEXT NOT NULL,
  subject_column TEXT NOT NULL,
  subject_key TEXT NOT NULL DEFAULT 'subject',
  action TEXT NOT NULL,
  anonymize_json TEXT,
  export_columns_json TEXT,
  position INTEGER NOT NULL DEFAULT 100,
  note TEXT,
  PRIMARY KEY (table_name, subject_column)
);

-- The block's own table is personal data too: consents are exported, and deleted by an erasure
-- unless the app keeps them ('keep') as proof of a past consent.
INSERT INTO blok_privacy_map (table_name, subject_column, subject_key, action, position, note)
  VALUES ('blok_privacy_consents', 'subject', 'subject', 'delete', 1000, 'consent history (@blok/privacy)')
  ON CONFLICT (table_name, subject_column) DO NOTHING;

-- blok_privacy_requests: one row per erasure, written in the erasure's own transaction: who asked,
-- why, and how many rows of each table it deleted, anonymized or kept. The subject is stored as
-- the SHA-256 of its id, never in clear, so the receipt outlives the data it erased.
CREATE TABLE IF NOT EXISTS blok_privacy_requests (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  subject_hash TEXT NOT NULL,
  requested_by TEXT,
  reason TEXT,
  summary_json TEXT NOT NULL,
  at TEXT NOT NULL,
  step_key TEXT
);
CREATE INDEX IF NOT EXISTS blok_privacy_requests_subject ON blok_privacy_requests (subject_hash, at);
CREATE UNIQUE INDEX IF NOT EXISTS blok_privacy_requests_step_key ON blok_privacy_requests (step_key);
