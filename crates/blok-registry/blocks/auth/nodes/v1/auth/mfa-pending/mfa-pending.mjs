// Official @blok/auth second-factor hold (adapter: {{ADAPTER}}).
// For a user whose first factor a workflow has checked where no second factor came with it (an
// OpenID Connect callback, a passkey, a sign-in code or magic link): a user with a confirmed TOTP
// gets no session yet, only a pending token (five minutes, five tries, single use, only its
// SHA-256 kept) that auth/mfa-verify@1 takes with the authenticator or a recovery code. Any other
// user needs nothing more, and so does an e-mail no user has yet (the session step makes the user).
import { PENDING_TTL_SECONDS, confirmedTotp, fail, normalizeEmail, nowSeconds, openPending, scopeOf, userByEmail, userById } from "../lib/lib.mjs";

const NOT_REQUIRED = { required: false, pendingToken: null, expiresIn: 0 };

async function verifiedUserId(input, ctx) {
  const scope = scopeOf(input);
  if (input.userId != null) {
    const userId = String(input.userId);
    if (!userId) fail("invalid_input", "Give the userId of the user who passed the first factor.");
    // Another tenant's user is no one here: auth/issue-session@1 refuses it next.
    return scope.tenantId === null || (await userById(ctx, userId, scope)) ? userId : null;
  }
  const email = normalizeEmail(input.email);
  if (!email) fail("invalid_input", "Give the userId or the e-mail of the user who passed the first factor.");
  return (await userByEmail(ctx, email, scope))?.id ?? null;
}

export default async function execute(input, ctx) {
  const userId = await verifiedUserId(input, ctx);
  if (userId === null || !(await confirmedTotp(ctx, userId))) return NOT_REQUIRED;
  const pendingToken = await openPending(ctx, userId, nowSeconds(ctx));
  return { required: true, pendingToken, expiresIn: PENDING_TTL_SECONDS };
}
