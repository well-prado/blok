// @blok/auth shared code: each tenant has users of its own (module auth/lib@1, `--with tenants`,
// docs/guides/auth-tenants.md). The same e-mail in two tenants is two users, and what one tenant gave (a
// session, a code, a link, a key) finds nothing in another. A step that says no tenant fails: it
// never falls back to every user of the app.

/** For a read by a user's id, which one user has. The row says its tenant. */
export const UNSCOPED = {
  tenantId: null,
  column: ", tenant_id",
  and: () => "",
  owner: () => "",
  value: () => "",
  params: [],
  unique: (column) => column,
};

/**
 * The scope of a step's input, its `tenantId`. `and(n)`, `owner(column, n)` and `value(n)` are the
 * SQL that reads `params` as `$n`.
 */
export function scopeOf(input) {
  const tenantId = input?.tenantId;
  if (typeof tenantId !== "string" || !/^[A-Za-z0-9._:-]{1,128}$/.test(tenantId)) {
    throw new Error("tenantId is missing: each tenant has its own users, so the step says which one (letters, digits and . _ : -).");
  }
  return {
    tenantId,
    column: ", tenant_id",
    and: (n) => ` AND tenant_id = $${n}`,
    owner: (column, n) => ` AND ${column} IN (SELECT id FROM blok_auth_users WHERE tenant_id = $${n})`,
    value: (n) => `, $${n}`,
    params: [tenantId],
    unique: (column) => `tenant_id, ${column}`,
  };
}

/** The tenant a row belongs to, in an answer. */
export const TENANT_COLUMN = ", tenant_id";
export const tenantOf = (row) => ({ tenantId: row.tenant_id });

/** The access token's `tenant_id`, which a workflow reads as `${auth.tenantId}`. */
export function tenantClaim(user) {
  if (!user.tenant_id) throw new Error("A session needs its user's tenant.");
  return { tenant_id: user.tenant_id };
}
