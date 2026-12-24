// @blok/auth shared code: one group of users for the whole app (module auth/lib@1).
// `blokctl add block @blok/auth --db sql --with tenants` replaces this file with one that keeps
// the users of each tenant apart (docs/guides/auth-tenants.md). Everything the block's SQL needs to
// know about tenants is here: without them each part below adds nothing.

/** For a read by a user's id, which one user has. */
export const UNSCOPED = {
  tenantId: null,
  column: "",
  and: () => "",
  owner: () => "",
  value: () => "",
  params: [],
  unique: (column) => column,
};

/** The scope of a step's input: the whole app. */
export function scopeOf(input) {
  if (input?.tenantId != null) {
    throw new Error("This app keeps one group of users: run `blokctl add block @blok/auth --with tenants` before passing tenantId.");
  }
  return UNSCOPED;
}

/** What a row says about its tenant: nothing here. */
export const TENANT_COLUMN = "";
export const tenantOf = () => ({});
export const tenantClaim = () => ({});
