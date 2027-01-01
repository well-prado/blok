// Official @blok/auth session opener (adapter: {{ADAPTER}}).
// Opens a session for a user the workflow has ALREADY verified (a code, a magic link, a provider,
// a passkey): the same 15-minute access token and single-use refresh token as
// auth/verify-credentials@1. It never decides whether the caller may sign in; the step before it
// does. A user it makes has no password (password_hash "!", which no password verifies). A user
// with a confirmed TOTP still gives `totpCode`: the second factor holds on every sign-in path.
// An `email` is one the workflow verified: the first time, for a user who signed up with a password,
// what was opened before (password, sessions, API keys, passkeys) ends (claimEmail). A `credentialId` is
// the passkey a step before checked: one deleted since then opens nothing.
import {
  NO_PASSWORD, claimEmail, createUser, fail, holdPasskey, normalizeEmail, nowSeconds, requireSecondFactor, scopeOf, signIn, userByEmail, userById,
} from "../lib/lib.mjs";

async function findOrCreate(input, ctx) {
  const scope = scopeOf(input);
  const userId = input.userId == null ? null : String(input.userId);
  const email = input.email == null ? null : normalizeEmail(input.email);
  if (input.email != null && !email) fail("invalid_input", "email is not an e-mail address.");
  if (userId === "" || (userId === null && !email)) fail("invalid_input", "Give the userId or the email of the verified user.");
  let user = userId !== null ? await userById(ctx, userId, scope) : await userByEmail(ctx, email, scope);
  if (user && userId !== null && email && user.email !== email) fail("unknown_user", "No user has this id and e-mail.");
  if (!user && userId === null && input.createIfMissing === true) {
    ({ user } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", scope));
  }
  if (!user) fail("unknown_user", "No such user.");
  return user;
}

export default async function execute(input, ctx) {
  const user = await findOrCreate(input, ctx);
  const now = nowSeconds(ctx);
  await requireSecondFactor(ctx, user.id, input.totpCode, now);
  if (input.credentialId != null) await holdPasskey(ctx, user.id, input.credentialId);
  if (input.email != null) await claimEmail(ctx, user, now);
  return signIn(ctx, user, now);
}
