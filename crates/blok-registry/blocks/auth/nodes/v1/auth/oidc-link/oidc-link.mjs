// Official @blok/auth OpenID Connect sign-in, step 3 (adapter: {{ADAPTER}}).
// Maps the claims of an id_token jwt/verify@1 accepted to a user: the identity (issuer, sub) it
// was linked to before, else the user of its e-mail when the provider says the e-mail is verified
// (linked from now on; what a password sign-up opened before that proof ends), else a new passwordless user when the step allows sign-up. The nonce must
// be the one auth/oidc-start@1 sent, so a token minted for another sign-in is refused.
import { NO_PASSWORD, claimEmail, createUser, fail, normalizeEmail, nowSeconds, sameText, scopeOf, userByEmail, userById } from "../lib/lib.mjs";

async function identity(ctx, issuer, subject, scope) {
  return (
    await ctx.sql(`SELECT user_id FROM blok_auth_identities WHERE issuer = $1 AND subject = $2${scope.and(3)}`, [issuer, subject, ...scope.params])
  ).rows[0];
}

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const claims = input.claims ?? {};
  const issuer = String(input.issuer ?? "");
  const subject = typeof claims.sub === "string" ? claims.sub : "";
  if (!subject || claims.iss !== issuer || !sameText(claims.nonce ?? "", input.nonce ?? "") || !input.nonce) {
    fail("invalid_id_token", "The id_token is not the answer to this sign-in.");
  }
  const now = nowSeconds(ctx);
  const known = await identity(ctx, issuer, subject, scope);
  if (known) {
    const user = await userById(ctx, known.user_id, scope);
    if (!user) fail("unknown_user", "The user linked to this identity is gone.");
    return { userId: user.id, email: user.email, created: false, linked: false };
  }
  const email = normalizeEmail(claims.email);
  if (!email || !(claims.email_verified === true || claims.email_verified === "true")) {
    fail("email_unverified", "The identity provider did not vouch for an e-mail address.");
  }
  let user = await userByEmail(ctx, email, scope);
  let created = false;
  if (!user) {
    if (input.allowSignup === false) fail("unknown_user", "No user has this e-mail.");
    ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", scope));
  }
  if (!created) await claimEmail(ctx, user, now);
  await ctx.sql(
    `INSERT INTO blok_auth_identities (issuer, subject, user_id, email, created_at${scope.column}) VALUES ($1, $2, $3, $4, $5${scope.value(6)}) ON CONFLICT (${scope.unique("issuer, subject")}) DO NOTHING`,
    [issuer, subject, user.id, email, now, ...scope.params],
  );
  const linked = await identity(ctx, issuer, subject, scope);
  if (linked.user_id !== user.id) fail("invalid_id_token", "This identity was just linked to another user.");
  return { userId: user.id, email: user.email, created, linked: true };
}
