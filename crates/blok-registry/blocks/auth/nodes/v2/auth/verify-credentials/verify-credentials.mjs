// Official @blok/auth credential verifier with the second factor, contract @2 (adapter: {{ADAPTER}}).
// The password check of @1, then a user with a confirmed TOTP gives `totpCode`: an authenticator
// code or a recovery code (`totp_required` without one, `invalid_totp` for a wrong or used one).
// The session is opened as auth/issue-session@1 opens it.
import { checkCredentials, nowSeconds, requireSecondFactor, signIn } from "../../../v1/auth/lib/lib.mjs";

export default async function execute(input, ctx) {
  const row = await checkCredentials(ctx, input, "{{ADAPTER}}");
  const now = nowSeconds(ctx);
  await requireSecondFactor(ctx, row.id, input.totpCode, now);
  return signIn(ctx, row, now);
}
