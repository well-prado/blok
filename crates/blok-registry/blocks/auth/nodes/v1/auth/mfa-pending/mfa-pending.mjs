// Official @blok/auth second-factor hold (adapter: {{ADAPTER}}).
// For a user whose first factor a workflow has checked where no code could come with it (an
// OpenID Connect callback): a user with a confirmed TOTP gets no session yet, only a pending token
// (five minutes, five tries, single use, only its SHA-256 kept) that auth/mfa-verify@1 takes
// with the authenticator or a recovery code. Any other user needs nothing more.
import { PENDING_TTL_SECONDS, confirmedTotp, fail, nowSeconds, openPending } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  if (!userId) fail("invalid_input", "Give the userId of the user who passed the first factor.");
  if (!(await confirmedTotp(ctx, userId))) return { required: false, pendingToken: null, expiresIn: 0 };
  const pendingToken = await openPending(ctx, userId, nowSeconds(ctx));
  return { required: true, pendingToken, expiresIn: PENDING_TTL_SECONDS };
}
