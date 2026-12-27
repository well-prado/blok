// Official @blok/auth TOTP check (adapter: {{ADAPTER}}).
// Checks a code from the user's authenticator against their secret (one 30-second step of drift
// each way, every candidate compared in constant time) and spends its time step, so a code works
// once. The first right code confirms a pending enrollment and answers the user's ten recovery codes.
import { CLAIMED_JUST_NOW, claimedJustNow, fail, nowSeconds, replaceRecoveryCodes, spendTotp } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  const row = (
    await ctx.sql("SELECT user_id, secret, confirmed_at FROM blok_auth_totp WHERE user_id = $1", [userId])
  ).rows[0];
  if (!row) fail("totp_not_enrolled", "Two-factor sign-in is not set up for this user.");
  const now = nowSeconds(ctx);
  if (row.confirmed_at == null && (await claimedJustNow(ctx, userId, now))) fail("invalid_totp", CLAIMED_JUST_NOW);
  if (!(await spendTotp(ctx, row, input.code, now))) {
    fail("invalid_totp", "The authenticator code is wrong or was already used.");
  }
  const confirmedNow = row.confirmed_at == null;
  const recoveryCodes = confirmedNow ? await replaceRecoveryCodes(ctx, userId, now) : [];
  return { userId, enabled: true, confirmedNow, recoveryCodes };
}
