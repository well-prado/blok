-- 0001_core.sql: applied once, in its own transaction, by `blokctl migrate up` and when
-- `blokctl serve` or `blokctl dev` boots. Once applied it never changes: the next change
-- goes in a new file (`blokctl migrate new <name>`). Runs on SQLite (dev) and Postgres.
--
-- The BLOK Cloud control plane (docs/architecture/blok-cloud/panel-v1.md §3).
-- Portable types only: ids and timestamps are TEXT (ISO 8601 UTC, `toISOString()`, so they
-- sort as text), counters BIGINT, JSON TEXT. `*_sealed` columns hold `v1:<iv>:<ciphertext>`
-- (cloud/lib/seal.ts). Enum values are checked by the nodes, not by CHECK constraints, so a
-- new status needs no SQLite table rebuild.

-- @blok/auth's users table, as its handler creates it, so the signup gate can read it before
-- the first login. The handler's own CREATE TABLE IF NOT EXISTS then does nothing.
CREATE TABLE IF NOT EXISTS blok_auth_users (
  id TEXT PRIMARY KEY,
  email TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  adapter TEXT NOT NULL,
  created_at TEXT NOT NULL
);

-- status: deploying | running | asleep | failed. tier: hibernate | always_on.
CREATE TABLE cloud_projects (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  slug TEXT NOT NULL UNIQUE,
  repo TEXT NOT NULL,
  installation_id BIGINT,
  branch TEXT NOT NULL,
  root_dir TEXT NOT NULL,
  tier TEXT NOT NULL,
  region TEXT NOT NULL,
  url TEXT,
  status TEXT NOT NULL,
  current_deploy_id TEXT,
  pending_json TEXT,
  created_at TEXT NOT NULL
);

-- kind: push | manual | cli | rollback.
-- status: queued | building | starting | live | failed | superseded.
-- settings_json: {branch, root_dir, plan, region, env: [{key, kind, version}],
-- connections: [{name, fields, version}]}, the versions of cloud_env / cloud_connections rows
-- this deploy uses, never their values.
CREATE TABLE cloud_deploys (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES cloud_projects (id),
  n BIGINT NOT NULL,
  kind TEXT NOT NULL,
  sha TEXT,
  message TEXT,
  branch TEXT NOT NULL,
  status TEXT NOT NULL,
  failed_step TEXT,
  phases_json TEXT NOT NULL,
  image TEXT,
  image_digest TEXT,
  revision TEXT,
  settings_json TEXT NOT NULL,
  acr_run_id TEXT,
  log_link TEXT,
  created_at TEXT NOT NULL,
  finished_at TEXT,
  run_id TEXT,
  UNIQUE (project_id, n)
);
CREATE INDEX cloud_deploys_status ON cloud_deploys (status, created_at);

-- Rows are never updated: a change is a new version, so a rollback finds the old values.
-- kind: variable | public | secret.
CREATE TABLE cloud_env (
  project_id TEXT NOT NULL REFERENCES cloud_projects (id),
  key TEXT NOT NULL,
  kind TEXT NOT NULL,
  value_sealed TEXT NOT NULL,
  version BIGINT NOT NULL,
  PRIMARY KEY (project_id, key, version)
);

-- fields_sealed: the sealed JSON object of the connection's fields. Versioned like cloud_env.
CREATE TABLE cloud_connections (
  project_id TEXT NOT NULL REFERENCES cloud_projects (id),
  name TEXT NOT NULL,
  fields_sealed TEXT NOT NULL,
  version BIGINT NOT NULL,
  PRIMARY KEY (project_id, name, version)
);

-- status: pending_dns | verifying | issuing | active | failed. A host binds to one app.
CREATE TABLE cloud_domains (
  host TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES cloud_projects (id),
  status TEXT NOT NULL,
  cname_target TEXT,
  txt_name TEXT,
  txt_value TEXT,
  cert_id TEXT,
  error TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX cloud_domains_project ON cloud_domains (project_id);

CREATE TABLE cloud_databases (
  project_id TEXT PRIMARY KEY REFERENCES cloud_projects (id),
  server TEXT NOT NULL,
  db_name TEXT NOT NULL,
  role TEXT NOT NULL,
  password_sealed TEXT NOT NULL
);

-- The one GitHub App of this control plane.
CREATE TABLE cloud_github (
  id BIGINT PRIMARY KEY CHECK (id = 1),
  app_id BIGINT NOT NULL,
  slug TEXT NOT NULL,
  client_id TEXT NOT NULL,
  private_key_sealed TEXT NOT NULL,
  webhook_secret_sealed TEXT NOT NULL,
  created_at TEXT NOT NULL
);

-- kind: cron | run. woke_at is NULL until the clock woke the app for it.
CREATE TABLE cloud_wakes (
  project_id TEXT NOT NULL REFERENCES cloud_projects (id),
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  target TEXT NOT NULL,
  reason TEXT,
  woke_at TEXT,
  PRIMARY KEY (project_id, kind, target, at)
);
CREATE INDEX cloud_wakes_due ON cloud_wakes (woke_at, at);

-- Append-only: nodes only INSERT and SELECT it. Restricting the app role to those two grants
-- is a Postgres-only statement, so it belongs to the role setup, not to this portable file.
CREATE TABLE cloud_audit (
  id TEXT PRIMARY KEY,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  object TEXT NOT NULL,
  data_json TEXT NOT NULL
);
CREATE INDEX cloud_audit_at ON cloud_audit (at);
CREATE INDEX cloud_audit_object ON cloud_audit (object, at);
