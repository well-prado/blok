-- @blok/auth --with tenants, part 2 of 2 (Postgres): an e-mail, and an identity of a provider, is
-- unique inside its tenant and no longer in the whole app. Only the two rules change: no row is
-- touched. Never edit this file once shipped: a schema change is a new migration.
-- blok:allow-destructive

ALTER TABLE blok_auth_users ADD CONSTRAINT blok_auth_users_tenant_email UNIQUE (tenant_id, email);
ALTER TABLE blok_auth_users DROP CONSTRAINT blok_auth_users_email_key;

ALTER TABLE blok_auth_identities DROP CONSTRAINT blok_auth_identities_pkey;
ALTER TABLE blok_auth_identities ADD PRIMARY KEY (tenant_id, issuer, subject);
