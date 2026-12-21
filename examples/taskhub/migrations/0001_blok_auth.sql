-- @blok/auth: users and refresh tokens (ADR 0044). The same tables, columns and types the 2.x
-- handlers created at run time, so an app upgrading from 2.x keeps every user and session.
-- Never edit this file once shipped: a schema change is a new migration (blok_auth_3.sql).

CREATE TABLE IF NOT EXISTS blok_auth_users (
  id TEXT PRIMARY KEY,
  email TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  adapter TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS blok_auth_refresh_tokens (
  token_hash TEXT PRIMARY KEY,
  family_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  used_at BIGINT,
  revoked_at BIGINT,
  created_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS blok_auth_refresh_tokens_family ON blok_auth_refresh_tokens (family_id);
