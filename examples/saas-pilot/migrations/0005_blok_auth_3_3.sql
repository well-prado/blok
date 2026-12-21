-- @blok/auth 3.3: passkeys (WebAuthn, `--with passkeys`, ADR 0044). Only SHA-256 of a challenge is
-- kept; times are unix seconds. Never edit this file once shipped: a schema change is a new migration.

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
