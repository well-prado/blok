-- @blok/auth --with tenants, part 2 of 2 (SQLite): an e-mail, and an identity of a provider, is
-- unique inside its tenant and no longer in the whole app. SQLite cannot drop such a rule, so both
-- tables are made again with every row. Never edit this file once it ran.
-- blok:allow-destructive

-- Making a table again would lose what the app added to it (a column, an index, a trigger), and
-- a foreign key of the app to it could delete the app's rows. Then this stops, with nothing changed:
-- the file has not run, so add those columns, indexes and triggers to it below, or drop the key first.
CREATE TABLE blok_auth_tenants_check (
  found TEXT,
  CONSTRAINT "the app added columns, indexes, triggers or foreign keys to blok_auth_users or blok_auth_identities: see this migration" CHECK (found IS NULL)
);
INSERT INTO blok_auth_tenants_check
  SELECT name FROM pragma_table_info('blok_auth_users')
   WHERE name NOT IN ('id', 'email', 'password_hash', 'adapter', 'created_at', 'tenant_id');
INSERT INTO blok_auth_tenants_check
  SELECT name FROM pragma_table_info('blok_auth_identities')
   WHERE name NOT IN ('issuer', 'subject', 'user_id', 'email', 'created_at', 'tenant_id');
INSERT INTO blok_auth_tenants_check
  SELECT name FROM sqlite_master
   WHERE tbl_name IN ('blok_auth_users', 'blok_auth_identities') AND type IN ('index', 'trigger')
     AND sql IS NOT NULL AND name <> 'blok_auth_identities_user';
INSERT INTO blok_auth_tenants_check
  SELECT m.name FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f
   WHERE m.type = 'table' AND lower(f."table") IN ('blok_auth_users', 'blok_auth_identities');
DROP TABLE blok_auth_tenants_check;

CREATE TABLE blok_auth_users_next (
  id TEXT PRIMARY KEY,
  email TEXT NOT NULL,
  password_hash TEXT NOT NULL,
  adapter TEXT NOT NULL,
  created_at TEXT NOT NULL,
  tenant_id TEXT NOT NULL DEFAULT 'main',
  UNIQUE (tenant_id, email)
);
INSERT INTO blok_auth_users_next (id, email, password_hash, adapter, created_at, tenant_id)
  SELECT id, email, password_hash, adapter, created_at, tenant_id FROM blok_auth_users;
DROP TABLE blok_auth_users;
ALTER TABLE blok_auth_users_next RENAME TO blok_auth_users;

CREATE TABLE blok_auth_identities_next (
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  user_id TEXT NOT NULL,
  email TEXT,
  created_at BIGINT NOT NULL,
  tenant_id TEXT NOT NULL DEFAULT 'main',
  PRIMARY KEY (tenant_id, issuer, subject)
);
INSERT INTO blok_auth_identities_next (issuer, subject, user_id, email, created_at, tenant_id)
  SELECT issuer, subject, user_id, email, created_at, tenant_id FROM blok_auth_identities;
DROP TABLE blok_auth_identities;
ALTER TABLE blok_auth_identities_next RENAME TO blok_auth_identities;
CREATE INDEX blok_auth_identities_user ON blok_auth_identities (user_id);
