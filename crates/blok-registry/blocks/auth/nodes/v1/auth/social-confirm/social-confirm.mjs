// Official @blok/auth: ends a held Google, GitHub or Apple sign-in once its e-mail is proved (adapter: {{ADAPTER}}).
// `email` and `challengeId` are what auth/verify-code@1 answered. They must be the held sign-in's own;
// the hold is spent once, and the identity joins the user of that e-mail (a new passwordless one when
// nobody has it). A user with two-factor on gives the second factor first: nothing is linked before.
import { NO_PASSWORD, claimEmail, confirmedTotp, createUser, fail, normalizeEmail, nowSeconds, userByEmail } from "../lib/lib.mjs";
import { holdForSecondFactor, linkIdentity, socialPending, spendHeld } from "../lib/social.mjs";
import { UNSCOPED } from "../lib/tenancy.mjs";

export default async function execute(input, ctx) {
  const row = await socialPending(ctx, input.pendingToken);
  const email = normalizeEmail(input.email);
  if (!email || row.email !== email || !row.challenge_id || row.challenge_id !== input.challengeId) {
    fail("invalid_pending", "This code is for another sign-in; start again.");
  }
  await spendHeld(ctx, row);
  let user = await userByEmail(ctx, email, UNSCOPED);
  let created = false;
  if (!user) {
    if (input.allowSignup === false) fail("unknown_user", "No user has this e-mail.");
    ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", UNSCOPED));
  }
  const identity = { provider: row.provider, issuer: row.issuer, subject: row.subject, account: row.account, email, returnTo: row.return_to };
  const answer = { userId: user.id, email, created, provider: row.provider, returnTo: row.return_to ?? null, mfaToken: null };
  if (await confirmedTotp(ctx, user.id)) return { ...answer, userId: null, mfaToken: await holdForSecondFactor(ctx, identity, user.id) };
  if (!created) await claimEmail(ctx, user, nowSeconds(ctx));
  await linkIdentity(ctx, identity, user);
  return answer;
}
