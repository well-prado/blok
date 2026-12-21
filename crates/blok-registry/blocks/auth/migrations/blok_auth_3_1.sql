-- @blok/auth 3.1: recovery codes of the TOTP second factor (auth/totp-challenge@1 answers the first
-- ten, auth/totp-recovery-codes@1 replaces them; sign-in spends one in place of totpCode). Only
-- SHA-256(userId:code) is kept; times are unix seconds.
CREATE TABLE IF NOT EXISTS blok_auth_recovery_codes (
  user_id TEXT NOT NULL,
  code_hash TEXT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL,
  PRIMARY KEY (user_id, code_hash)
);

-- OpenID Connect sign-in (auth/oidc-start@1, auth/oidc-exchange@1): one row per sign-in started,
-- spent once by the callback. Only the state's SHA-256 is kept; the PKCE verifier and nonce live
-- ten minutes.
CREATE TABLE IF NOT EXISTS blok_auth_oidc_states (
  state_hash TEXT PRIMARY KEY,
  issuer TEXT NOT NULL,
  code_verifier TEXT NOT NULL,
  nonce TEXT NOT NULL,
  return_to TEXT,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);

-- The provider identities (issuer, sub) linked to users (auth/oidc-link@1).
CREATE TABLE IF NOT EXISTS blok_auth_identities (
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  user_id TEXT NOT NULL,
  email TEXT,
  created_at BIGINT NOT NULL,
  PRIMARY KEY (issuer, subject)
);
CREATE INDEX IF NOT EXISTS blok_auth_identities_user ON blok_auth_identities (user_id);
