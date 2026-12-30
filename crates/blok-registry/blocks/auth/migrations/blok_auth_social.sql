-- @blok/auth --with social: a sign-in with Google or GitHub that waits for a code sent by e-mail,
-- because the provider does not answer for the address. Only SHA-256 of the token is kept; times are
-- unix seconds. Never edit this file once shipped: a schema change is a new migration.
CREATE TABLE IF NOT EXISTS blok_auth_social_pending (
  token_hash TEXT PRIMARY KEY,
  provider TEXT NOT NULL,
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  -- The address to prove, and whether the provider named it (1) or the person typed it (0).
  email TEXT,
  email_fixed INTEGER NOT NULL,
  return_to TEXT,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_social_pending_expires ON blok_auth_social_pending (expires_at);
