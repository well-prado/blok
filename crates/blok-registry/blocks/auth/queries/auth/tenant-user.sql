-- @blok/auth --with tenants: the signed-in user, when they belong to the tenant whose site was called
-- (the access rule `tenant` of blok.json). No row for another tenant's user: the route answers 403.
SELECT u.id AS "userId", u.tenant_id AS "tenantId", h.host
  FROM blok_auth_users u
  JOIN blok_auth_tenant_hosts h ON h.tenant_id = u.tenant_id
 WHERE u.id = :userId AND h.host = lower(COALESCE(:forwardedHost, :host))
