// Official @blok/auth: the second factor of a Google, GitHub or Apple sign-in (adapter: {{ADAPTER}}).
// Ends what auth/social-link@1 or auth/social-confirm@1 held for it: each try spends one of the hold's
// five first, the authenticator or a recovery code is checked as at every sign-in, and only then is
// the account linked and the session opened, once.
import { confirmedTotp, fail, nowSeconds, requireSecondFactor, signIn, spendPending, tryPending, userById } from "../lib/lib.mjs";
import { heldForSecondFactor, linkIdentity, spendHeld } from "../lib/social.mjs";

export default async function execute(input, ctx) {
  const now = nowSeconds(ctx);
  const row = await heldForSecondFactor(ctx, input.pendingToken);
  const userId = await tryPending(ctx, input.pendingToken, now);
  if (userId !== row.user_id) fail("invalid_pending", "This sign-in is another user's; start again.");
  const user = await userById(ctx, userId);
  if (!user) fail("unknown_user", "No such user.");
  // Held for the second factor, so never opened without one: TOTP turned off since means start over.
  if (!(await confirmedTotp(ctx, user.id))) fail("invalid_pending", "Two-factor sign-in was turned off; sign in again.");
  await requireSecondFactor(ctx, user.id, input.totpCode, now);
  await spendPending(ctx, input.pendingToken, now);
  await spendHeld(ctx, row);
  await linkIdentity(ctx, row, user);
  return { ...(await signIn(ctx, user, now)), returnTo: row.return_to ?? null };
}
