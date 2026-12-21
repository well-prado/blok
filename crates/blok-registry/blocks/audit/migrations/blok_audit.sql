-- @blok/audit 1.0.0 (ADR 0042): an append-only, hash-chained audit trail.
-- Each event carries the SHA-256 of the one before it in its stream (prev_hash) and its own (hash),
-- so audit/verify@1 recomputes the chain and names the first row that changed. seq is gap-free per
-- stream: (stream, seq) is unique and audit/append@1 inserts only while the head it read is still
-- the head, so two appends never share a number. Rows are never updated or deleted by the block.
CREATE TABLE IF NOT EXISTS blok_audit_events (
  id TEXT PRIMARY KEY,
  stream TEXT NOT NULL,
  seq BIGINT NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  entity_type TEXT,
  entity_id TEXT,
  before_json TEXT,
  after_json TEXT,
  meta_json TEXT,
  at TEXT NOT NULL,
  prev_hash TEXT NOT NULL,
  hash TEXT NOT NULL,
  step_key TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS blok_audit_events_stream_seq ON blok_audit_events (stream, seq);
CREATE UNIQUE INDEX IF NOT EXISTS blok_audit_events_step_key ON blok_audit_events (step_key);
CREATE INDEX IF NOT EXISTS blok_audit_events_entity ON blok_audit_events (entity_type, entity_id, at);
CREATE INDEX IF NOT EXISTS blok_audit_events_actor ON blok_audit_events (actor, at);
CREATE INDEX IF NOT EXISTS blok_audit_events_at ON blok_audit_events (at, id);

-- The chain heads audit/seal@1 recorded: each names the hash an event had when it was sealed, so a
-- verify finds a rewritten or cut chain. Copy them out of the database (an object store, a log) to
-- catch someone who can rewrite this table too.
CREATE TABLE IF NOT EXISTS blok_audit_seals (
  stream TEXT NOT NULL,
  seq BIGINT NOT NULL,
  hash TEXT NOT NULL,
  sealed_at TEXT NOT NULL,
  PRIMARY KEY (stream, seq)
);
