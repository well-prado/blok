// Official @blok/auth: the address a held Google or GitHub sign-in has to prove (adapter: {{ADAPTER}}).
// Answers it, for auth/request-code@1 and auth/verify-code@1. When the provider named none, `email` is
// the one the person types; an address the provider named is never replaced.
import { fail, normalizeEmail } from "../lib/lib.mjs";
import { socialPending } from "../lib/social.mjs";

export default async function execute(input, ctx) {
  const row = await socialPending(ctx, input.pendingToken);
  let email = row.email ?? null;
  if (input.email != null && Number(row.email_fixed) === 0) {
    email = normalizeEmail(input.email);
    if (!email) fail("invalid_input", "This is not a valid e-mail address.");
    await ctx.sql("UPDATE blok_auth_social_pending SET email = $1 WHERE token_hash = $2 AND email_fixed = 0 AND used_at IS NULL", [email, row.token_hash]);
  }
  if (!email) fail("invalid_input", "Give the e-mail address to confirm.");
  return { provider: row.provider, email, returnTo: row.return_to ?? null };
}
