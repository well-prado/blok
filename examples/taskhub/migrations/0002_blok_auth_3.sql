-- @blok/auth 3: the tables of the sign-in modes (ADR 0044). Codes, link nonces and API keys are
-- kept only as SHA-256 hashes; times are unix seconds.

-- Login by code (auth/request-code@1, auth/verify-code@1): one row per code sent.
CREATE TABLE IF NOT EXISTS blok_auth_codes (
  id TEXT PRIMARY KEY,
  email TEXT NOT NULL,
  code_hash TEXT NOT NULL,
  attempts INTEGER NOT NULL,
  max_attempts INTEGER NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_codes_email ON blok_auth_codes (email, created_at);

-- Magic links (auth/magic-link@1, auth/magic-link-verify@1): one row per link, spent once.
CREATE TABLE IF NOT EXISTS blok_auth_magic_links (
  token_hash TEXT PRIMARY KEY,
  email TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_magic_links_email ON blok_auth_magic_links (email);

-- API keys (auth/api-key-create@1, auth/api-key-verify@1, auth/api-key-revoke@1).
CREATE TABLE IF NOT EXISTS blok_auth_api_keys (
  id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  name TEXT NOT NULL,
  prefix TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE,
  scopes TEXT NOT NULL,
  expires_at BIGINT,
  last_used_at BIGINT,
  revoked_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_api_keys_user ON blok_auth_api_keys (user_id);

-- TOTP second factor (auth/totp-enroll@1, auth/totp-challenge@1): one secret per user, enforced
-- at every sign-in once confirmed. last_step refuses a code used before.
CREATE TABLE IF NOT EXISTS blok_auth_totp (
  user_id TEXT PRIMARY KEY,
  secret TEXT NOT NULL,
  confirmed_at BIGINT,
  last_step BIGINT,
  created_at BIGINT NOT NULL
);
