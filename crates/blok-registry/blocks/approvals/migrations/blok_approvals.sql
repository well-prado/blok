-- @blok/approvals 1.0.0 (BLOK-420): questions a run asks people, who may answer, and the trail.
-- A later schema change is a new migration, never an edit of this one.
--
-- One row per question. status: open, approved, refused, answered, expired or withdrawn (the run
-- that asked failed or was stopped). round: 1, then 2 once it was handed to the next approvers.
-- step_key and handed_by: the steps that asked and that handed over, so a retried one does it once.
CREATE TABLE IF NOT EXISTS blok_approvals (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL,
  step_key TEXT UNIQUE,
  title TEXT NOT NULL,
  details TEXT NOT NULL DEFAULT '',
  kind TEXT NOT NULL,
  form_json TEXT NOT NULL DEFAULT '[]',
  requested_by TEXT,
  status TEXT NOT NULL,
  round INTEGER NOT NULL DEFAULT 1,
  on_expire TEXT NOT NULL,
  handed_by TEXT,
  expires_in_ms BIGINT NOT NULL,
  expires_at_ms BIGINT NOT NULL,
  created_at TEXT NOT NULL,
  decided_at TEXT,
  decided_by TEXT,
  decided_name TEXT,
  decided_via TEXT,
  comment TEXT,
  answer_json TEXT
);
CREATE INDEX IF NOT EXISTS blok_approvals_open ON blok_approvals (status, created_at);

-- Who may answer, in which round, and where each one is asked. token_hash: the SHA-256 of the
-- secret in that person's link; the link itself is never stored here.
CREATE TABLE IF NOT EXISTS blok_approval_approvers (
  approval_id TEXT NOT NULL,
  round INTEGER NOT NULL,
  approver_id TEXT NOT NULL,
  name TEXT,
  email TEXT,
  slack TEXT,
  telegram TEXT,
  whatsapp TEXT,
  token_hash TEXT NOT NULL UNIQUE,
  PRIMARY KEY (approval_id, round, approver_id)
);
CREATE INDEX IF NOT EXISTS blok_approval_approvers_person ON blok_approval_approvers (approver_id);

-- The trail, never updated: asked, sent, send_failed, reminded, denied (somebody who is not an
-- approver tried), handed_over, approved, refused, answered, expired.
CREATE TABLE IF NOT EXISTS blok_approval_events (
  id TEXT PRIMARY KEY,
  approval_id TEXT NOT NULL,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  who TEXT,
  via TEXT,
  detail TEXT
);
CREATE INDEX IF NOT EXISTS blok_approval_events_of ON blok_approval_events (approval_id, at);
