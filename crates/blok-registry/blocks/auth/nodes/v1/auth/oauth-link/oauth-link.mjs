// Official @blok/auth provider account linking (adapter: {{ADAPTER}}).
// Finds the user of a provider account: the one (provider, subject) was linked to before, even if
// its e-mail changed; else, only when the provider verified the e-mail, the user with that e-mail
// (made passwordless when none has it and createIfMissing), linking the account to it. An account
// with no verified e-mail and no link is refused: an unverified address could be someone else's.
import { NO_PASSWORD, createUser, fail, normalizeEmail, nowSeconds, userByEmail } from "../lib/lib.mjs";

async function linked(ctx, provider, subject, now) {
  const row = (
    await ctx.sql("SELECT user_id FROM blok_auth_identities WHERE provider = $1 AND subject = $2", [provider, subject])
  ).rows[0];
  if (!row) return null;
  await ctx.sql("UPDATE blok_auth_identities SET last_used_at = $1 WHERE provider = $2 AND subject = $3", [now, provider, subject]);
  return row.user_id;
}

export default async function execute(input, ctx) {
  const provider = String(input.provider ?? "").trim();
  const subject = String(input.subject ?? "").trim();
  if (!provider || !subject || provider.length > 200 || subject.length > 255) fail("invalid_input", "provider and subject are required.");
  const now = nowSeconds(ctx);
  const known = await linked(ctx, provider, subject, now);
  if (known) return { userId: known, created: false, linked: false };
  const email = input.email == null ? null : normalizeEmail(input.email);
  if (!email || input.emailVerified !== true) fail("email_not_verified", "The provider did not verify this account's e-mail.");
  let user = await userByEmail(ctx, email);
  let created = false;
  if (!user && input.createIfMissing === true) ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}"));
  if (!user) fail("unknown_user", "No account has this e-mail.");
  await ctx.sql(
    "INSERT INTO blok_auth_identities (provider, subject, user_id, email, created_at, last_used_at) VALUES ($1, $2, $3, $4, $5, $5) ON CONFLICT (provider, subject) DO NOTHING",
    [provider, subject, user.id, email, now],
  );
  // Another request may have linked the account first: the stored link wins.
  const userId = (await linked(ctx, provider, subject, now)) ?? user.id;
  return { userId, created, linked: true };
}
