// Official @blok/auth TOTP removal (adapter: {{ADAPTER}}).
// Turns two-factor sign-in off for a user who proves it once more: a right authenticator code or
// an unused recovery code (spent). Deletes the secret and every recovery code in one transaction;
// enrolling again starts over. A pending (unconfirmed) enrollment is simply dropped.
import { fail, nowSeconds, spendSecondFactor } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  const row = (
    await ctx.sql("SELECT user_id, secret, confirmed_at FROM blok_auth_totp WHERE user_id = $1", [userId])
  ).rows[0];
  if (!row) fail("totp_not_enrolled", "Two-factor sign-in is not set up for this user.");
  if (row.confirmed_at != null && !(await spendSecondFactor(ctx, row, input.code, nowSeconds(ctx)))) {
    fail("invalid_totp", "The authenticator code is wrong or was already used.");
  }
  await ctx.sql([
    { sql: "DELETE FROM blok_auth_totp WHERE user_id = $1", params: [userId] },
    { sql: "DELETE FROM blok_auth_recovery_codes WHERE user_id = $1", params: [userId] },
  ]);
  return { userId, enabled: false };
}
