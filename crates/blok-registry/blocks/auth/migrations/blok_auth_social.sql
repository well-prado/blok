-- @blok/auth --with social: a sign-in with Google or GitHub that waits, for a code sent by e-mail
-- (the provider does not answer for the address) or for the second factor. Only SHA-256 of a token is
-- kept; times are unix seconds. Never edit this file once shipped: a schema change is a new migration.
CREATE TABLE IF NOT EXISTS blok_auth_social_pending (
  token_hash TEXT PRIMARY KEY,
  provider TEXT NOT NULL,
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  -- The account's name at the provider, for the page that asks for the code.
  account TEXT,
  -- The address to prove, and whether the provider named it (1) or the person typed it (0).
  email TEXT,
  email_fixed INTEGER NOT NULL,
  -- The code (blok_auth_codes.id) that ends this sign-in, and no other.
  challenge_id TEXT,
  -- Waiting for the second factor of this user, held in blok_auth_mfa_pending under this hash.
  user_id TEXT,
  mfa_hash TEXT,
  return_to TEXT,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_social_pending_expires ON blok_auth_social_pending (expires_at);
CREATE INDEX IF NOT EXISTS blok_auth_social_pending_mfa ON blok_auth_social_pending (mfa_hash);
