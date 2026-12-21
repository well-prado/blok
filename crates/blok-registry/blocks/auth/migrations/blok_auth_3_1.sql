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
