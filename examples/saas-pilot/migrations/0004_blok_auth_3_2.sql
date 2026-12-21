-- @blok/auth 3.2: sign-ins held for the second factor, and the OpenID Connect provider of a sign-in.
-- Only SHA-256 of a pending token is kept; times are unix seconds.

-- A sign-in whose first factor passed (an OpenID Connect callback) for a user with TOTP on: no
-- session until auth/issue-session@1 gets the pending token with a code (auth/mfa-pending@1 makes
-- it). Five minutes, five tries, spent once.
CREATE TABLE IF NOT EXISTS blok_auth_mfa_pending (
  token_hash TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  attempts INTEGER NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_mfa_pending_user ON blok_auth_mfa_pending (user_id);

-- The provider a sign-in started with (auth/oidc-start@1 ?provider=), so the callback trades the
-- code with the same one; null is the default provider of the oidc connection.
ALTER TABLE blok_auth_oidc_states ADD COLUMN provider TEXT;
