// Official @blok/auth recovery codes (adapter: {{ADAPTER}}).
// Answers ten new recovery codes for a user with TOTP on, replacing the old ones (used or not), once
// the user proves the second factor: a right authenticator code or an unused recovery code.
import { RECOVERY_CODES, confirmedTotp, fail, nowSeconds, replaceRecoveryCodes, spendSecondFactor } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  const row = await confirmedTotp(ctx, userId);
  if (!row) fail("totp_not_enrolled", "Two-factor sign-in is not on for this user.");
  const now = nowSeconds(ctx);
  if (!(await spendSecondFactor(ctx, row, input.code, now))) {
    fail("invalid_totp", "The authenticator code is wrong or was already used.");
  }
  const recoveryCodes = await replaceRecoveryCodes(ctx, userId, now);
  return { userId, recoveryCodes: recoveryCodes.slice(0, RECOVERY_CODES) };
}
