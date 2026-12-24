// Official @blok/auth second-factor finish (adapter: {{ADAPTER}}).
// Finishes a sign-in auth/mfa-pending@1 held: the pending token's user gives their authenticator
// code or a recovery code. Each try spends one of the token's attempts first (so parallel guesses
// cannot exceed them), the code is checked as at every sign-in, and the token is spent in a
// guarded update before the session opens, so it opens one session. The session is the one
// auth/issue-session@1 opens.
import { confirmedTotp, fail, nowSeconds, requireSecondFactor, scopeOf, signIn, spendPending, tryPending, userById } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const now = nowSeconds(ctx);
  const scope = scopeOf(input);
  const user = await userById(ctx, await tryPending(ctx, input.pendingToken, now), scope);
  if (!user) fail("unknown_user", "No such user.");
  // Held for the second factor, so never opened without one: TOTP turned off since means start over.
  if (!(await confirmedTotp(ctx, user.id))) fail("invalid_pending", "Two-factor sign-in was turned off; sign in again.");
  await requireSecondFactor(ctx, user.id, input.totpCode, now);
  await spendPending(ctx, input.pendingToken, now);
  return signIn(ctx, user, now);
}
