-- @blok/audit 1.1.0 (ADR 0044 §4, BLOK-163): seals shipped out of the database.
-- Someone who can rewrite blok_audit_events and blok_audit_seals together can rewrite the chain and
-- its seals so that they still agree. audit/anchor@1 sends each seal (stream, seq, hash, sealed_at)
-- to an anchor the app configures outside the database (connection "audit-anchor") and records here
-- that the anchor accepted it; audit/verify@1 compares the chain with the anchors given back to it.
-- This table only says what was sent: the proof is the copy the anchor keeps.
CREATE TABLE IF NOT EXISTS blok_audit_anchors (
  stream      TEXT NOT NULL,
  seq         BIGINT NOT NULL,
  hash        TEXT NOT NULL,             -- the sealed hash sent
  attempts    INTEGER NOT NULL DEFAULT 0,
  accepted_at TEXT,                      -- NULL until the anchor answered 2xx
  status      INTEGER,                   -- the anchor's last HTTP status (NULL: no answer)
  last_error  TEXT,
  receipt     TEXT,                      -- the start of the anchor's answer (a version id, an ETag)
  updated_at  TEXT NOT NULL,
  PRIMARY KEY (stream, seq)
);
CREATE INDEX IF NOT EXISTS blok_audit_anchors_pending ON blok_audit_anchors (accepted_at, stream, seq);
