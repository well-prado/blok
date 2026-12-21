-- @blok/auth 3.1: the tables of sign-in with a provider (OAuth 2 / OpenID Connect) and with
-- passkeys (WebAuthn) (ADR 0044). Secrets are kept only as SHA-256 hashes; times are unix seconds.
-- Never edit this file once shipped: a schema change is a new migration.

-- OAuth sign-ins in flight (auth/oauth-start@1, auth/oauth-exchange@1): one row per sign-in
-- started, spent once by its callback within 10 minutes. The state, the browser's flow token and
-- the nonce are kept hashed; the PKCE verifier is derived from the flow token and never stored.
CREATE TABLE IF NOT EXISTS blok_auth_oauth_flows (
  state_hash TEXT PRIMARY KEY,
  flow_hash TEXT NOT NULL,
  nonce_hash TEXT NOT NULL,
  provider TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_oauth_flows_expires ON blok_auth_oauth_flows (expires_at);

-- Provider accounts linked to users (auth/oauth-link@1): the same (provider, subject) is the same
-- user every time, even after the account changes its e-mail.
CREATE TABLE IF NOT EXISTS blok_auth_identities (
  provider TEXT NOT NULL,
  subject TEXT NOT NULL,
  user_id TEXT NOT NULL,
  email TEXT,
  created_at BIGINT NOT NULL,
  last_used_at BIGINT,
  PRIMARY KEY (provider, subject)
);
CREATE INDEX IF NOT EXISTS blok_auth_identities_user ON blok_auth_identities (user_id);

-- WebAuthn challenges (auth/passkey-*-options@1): single use, 5 minutes; a registration's is
-- bound to its user.
CREATE TABLE IF NOT EXISTS blok_auth_webauthn_challenges (
  challenge_hash TEXT PRIMARY KEY,
  purpose TEXT NOT NULL,
  user_id TEXT,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_webauthn_challenges_expires ON blok_auth_webauthn_challenges (expires_at);

-- Passkeys (auth/passkey-register@1, auth/passkey-verify@1): the credential id and COSE public
-- key (base64url), its algorithm and the last sign count seen.
CREATE TABLE IF NOT EXISTS blok_auth_passkeys (
  credential_id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  public_key TEXT NOT NULL,
  algorithm INTEGER NOT NULL,
  sign_count BIGINT NOT NULL,
  transports TEXT NOT NULL,
  name TEXT NOT NULL,
  backed_up INTEGER NOT NULL,
  created_at BIGINT NOT NULL,
  last_used_at BIGINT
);
CREATE INDEX IF NOT EXISTS blok_auth_passkeys_user ON blok_auth_passkeys (user_id);
