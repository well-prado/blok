-- @blok/auth --with tenants, part 1 of 2: which tenant (a reseller, a store, a company) each user,
-- sign-in and provider identity belongs to. Everyone the app had before is in the tenant `main`.
-- Never edit this file once shipped: a schema change is a new migration.

ALTER TABLE blok_auth_users ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'main';
ALTER TABLE blok_auth_codes ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'main';
ALTER TABLE blok_auth_magic_links ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'main';
ALTER TABLE blok_auth_oidc_states ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'main';
ALTER TABLE blok_auth_identities ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'main';

-- The site of each tenant (`shop-a.example`, in lower case, with the port when it is not the usual
-- one). A tenant may have many; a host nobody added serves no tenant. An app that keeps its
-- tenants' hosts in a table of its own reads that one in queries/auth/tenant.sql and
-- queries/auth/tenant-user.sql instead.
CREATE TABLE IF NOT EXISTS blok_auth_tenant_hosts (
  host TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_auth_tenant_hosts_tenant ON blok_auth_tenant_hosts (tenant_id);
