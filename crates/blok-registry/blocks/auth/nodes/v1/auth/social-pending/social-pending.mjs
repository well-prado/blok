// Official @blok/auth: a held Google, GitHub or Apple sign-in, as far as its page and its code need it
// (adapter: {{ADAPTER}}). Answers the address to prove and the account that waits. When the provider
// named no address, `email` is the one the person types; one the provider named is never replaced.
// `challengeId` is the code auth/request-code@1 made for this sign-in: only that one ends it.
import { fail, normalizeEmail } from "../lib/lib.mjs";
import { inWords, labelOf, socialPending } from "../lib/social.mjs";

export default async function execute(input, ctx) {
  const row = await socialPending(ctx, input.pendingToken);
  let email = row.email ?? null;
  if (input.email != null && Number(row.email_fixed) === 0) {
    email = normalizeEmail(input.email);
    if (!email) fail("invalid_input", "This is not a valid e-mail address.");
    // Another address needs a code of its own.
    await ctx.sql("UPDATE blok_auth_social_pending SET email = $1, challenge_id = NULL WHERE token_hash = $2 AND email_fixed = 0 AND used_at IS NULL", [email, row.token_hash]);
  }
  if (!email) fail("invalid_input", "Give the e-mail address to confirm.");
  if (input.challengeId != null) {
    await ctx.sql("UPDATE blok_auth_social_pending SET challenge_id = $1 WHERE token_hash = $2 AND used_at IS NULL", [input.challengeId, row.token_hash]);
  }
  return { provider: row.provider, label: labelOf(row.provider), account: row.account ?? null, email, message: inWords(input.error) };
}
