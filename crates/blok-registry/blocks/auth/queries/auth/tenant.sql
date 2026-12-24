-- @blok/auth --with tenants: the tenant whose site was called (the access rule `site` of blok.json).
-- `forwardedHost` is the visitor's host behind a proxy (BLOK Cloud, `blokctl edge`). No row: no
-- tenant has this site, and the route answers 403.
SELECT tenant_id AS "tenantId", host
  FROM blok_auth_tenant_hosts
 WHERE host = lower(COALESCE(:forwardedHost, :host))
