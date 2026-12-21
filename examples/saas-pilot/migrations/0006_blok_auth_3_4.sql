-- @blok/auth 3.4: the OpenID Connect provider (`--with provider`, ADR 0054 of BLOK Cloud). Only
-- SHA-256 of a code, device code or refresh token is kept; times are unix seconds. Never edit this
-- file once shipped: a schema change is a new migration.

-- The apps allowed to sign their users in here (auth/oauth-client-add@1). Redirect URIs match
-- exactly, never by prefix; lists are JSON arrays of strings. A public client (auth_method none)
-- has no secret and must use PKCE, as every client must.
CREATE TABLE IF NOT EXISTS blok_oauth_clients (
  client_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  secret_hash TEXT,
  auth_method TEXT NOT NULL,
  redirect_uris TEXT NOT NULL,
  post_logout_redirect_uris TEXT NOT NULL,
  grant_types TEXT NOT NULL,
  first_party INTEGER NOT NULL,
  created_at BIGINT NOT NULL,
  revoked_at BIGINT
);

-- Authorization codes (auth/oauth-authorize@1): single use, 60 seconds. A second use revokes the
-- refresh tokens issued from the code (RFC 6749 §4.1.2).
CREATE TABLE IF NOT EXISTS blok_oauth_codes (
  code_hash TEXT PRIMARY KEY,
  client_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  redirect_uri TEXT NOT NULL,
  code_challenge TEXT NOT NULL,
  nonce TEXT,
  scope TEXT NOT NULL,
  auth_time BIGINT NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_oauth_codes_expires ON blok_oauth_codes (expires_at);

-- ES256 signing keys (auth/oauth-rotate-keys@1): `next` is published before it signs, `current`
-- signs, `retired` stays in the JWKS until retire_after. The private key is sealed (AES-256-GCM)
-- under the oauth connection's secret.
CREATE TABLE IF NOT EXISTS blok_oauth_keys (
  kid TEXT PRIMARY KEY,
  alg TEXT NOT NULL,
  public_jwk TEXT NOT NULL,
  private_sealed TEXT NOT NULL,
  state TEXT NOT NULL,
  created_at BIGINT NOT NULL,
  activated_at BIGINT,
  retire_after BIGINT
);
-- One current key at a time: of two workers making the first key, one row stays.
CREATE UNIQUE INDEX IF NOT EXISTS blok_oauth_keys_one_current ON blok_oauth_keys (state) WHERE state = 'current';

-- Device authorization (RFC 8628; auth/oauth-device-start@1, auth/oauth-device-approve@1): ten
-- minutes; the address that asked, so an approval from another network is confirmed first.
CREATE TABLE IF NOT EXISTS blok_oauth_devices (
  device_code_hash TEXT PRIMARY KEY,
  user_code TEXT NOT NULL UNIQUE,
  client_id TEXT NOT NULL,
  scope TEXT NOT NULL,
  requester_ip TEXT,
  status TEXT NOT NULL,
  user_id TEXT,
  auth_time BIGINT,
  last_polled_at BIGINT,
  expires_at BIGINT NOT NULL,
  created_at BIGINT NOT NULL
);

-- Refresh tokens handed to clients: single use, rotated on every use; a spent one presented again
-- revokes its family. Kept apart from the app's own sessions (blok_auth_refresh_tokens), so a
-- client's token never opens a session of the provider app itself.
CREATE TABLE IF NOT EXISTS blok_oauth_refresh_tokens (
  token_hash TEXT PRIMARY KEY,
  family_id TEXT NOT NULL,
  client_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  scope TEXT NOT NULL,
  auth_time BIGINT NOT NULL,
  code_hash TEXT,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  revoked_at BIGINT,
  created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_oauth_refresh_tokens_family ON blok_oauth_refresh_tokens (family_id);
CREATE INDEX IF NOT EXISTS blok_oauth_refresh_tokens_code ON blok_oauth_refresh_tokens (code_hash);
CREATE INDEX IF NOT EXISTS blok_oauth_refresh_tokens_user ON blok_oauth_refresh_tokens (user_id, client_id);
