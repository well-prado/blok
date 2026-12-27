-- @blok/auth 3.6: accounts opened with a password for an e-mail nobody proved. Times are unix
-- seconds. Never edit this file once shipped: a schema change is a new migration.

-- One row per user who signed up with a password (allowSignup). The first sign-in that proves the
-- e-mail (a code, a link, a provider) sets claimed_at and ends what was opened before it, so an
-- account somebody opened with another person's e-mail is no way into it. A user with no row, like
-- everyone from before this migration, is never touched.
CREATE TABLE IF NOT EXISTS blok_auth_unproven_emails (
  user_id TEXT PRIMARY KEY,
  created_at BIGINT NOT NULL,
  claimed_at BIGINT
);
