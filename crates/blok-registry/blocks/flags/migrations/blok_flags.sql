-- @blok/flags 1.0.0: feature flags in the project database (ADR 0042).
-- A flag answers `value_json` to a subject a rule matches (rules_json, first match wins) or whose
-- stable bucket, sha256(key + ":" + subject) mod 10000, is below rollout_bp (basis points:
-- 2550 is 25.5%), and `default_json` to everyone else; a disabled flag answers its default.
CREATE TABLE IF NOT EXISTS blok_flags (
  key TEXT PRIMARY KEY,
  description TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 0,
  value_json TEXT NOT NULL DEFAULT 'true',
  default_json TEXT NOT NULL DEFAULT 'false',
  rules_json TEXT NOT NULL DEFAULT '[]',
  rollout_bp INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  updated_by TEXT
);
