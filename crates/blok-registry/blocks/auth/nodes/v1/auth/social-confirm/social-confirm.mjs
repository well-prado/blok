// Official @blok/auth: ends a held Google or GitHub sign-in once its e-mail is proved (adapter: {{ADAPTER}}).
// `email` is the one auth/verify-code@1 answered. It must be the held sign-in's own; the hold is spent
// once, and the identity joins the user of that e-mail (a new passwordless one when nobody has it).
import { NO_PASSWORD, claimEmail, createUser, fail, normalizeEmail, nowSeconds, userByEmail } from "../lib/lib.mjs";
import { linkIdentity, socialPending } from "../lib/social.mjs";
import { UNSCOPED } from "../lib/tenancy.mjs";

export default async function execute(input, ctx) {
  const row = await socialPending(ctx, input.pendingToken);
  const email = normalizeEmail(input.email);
  if (!email || row.email !== email) fail("invalid_pending", "This code is for another sign-in; start again.");
  const now = nowSeconds(ctx);
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_social_pending SET used_at = $1 WHERE token_hash = $2 AND email = $3 AND used_at IS NULL",
    [now, row.token_hash, email],
  );
  if (rowsAffected !== 1) fail("invalid_pending", "This sign-in was already finished; start again.");
  let user = await userByEmail(ctx, email, UNSCOPED);
  let created = false;
  if (!user) {
    if (input.allowSignup === false) fail("unknown_user", "No user has this e-mail.");
    ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", UNSCOPED));
  }
  if (!created) await claimEmail(ctx, user, now);
  await linkIdentity(ctx, { issuer: row.issuer, subject: row.subject, email }, user);
  return { userId: user.id, email, created, provider: row.provider, returnTo: row.return_to ?? null };
}
