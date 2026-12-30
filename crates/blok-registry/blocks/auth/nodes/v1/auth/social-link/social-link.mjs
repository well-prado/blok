// Official @blok/auth sign-in with Google or GitHub, step 3 (adapter: {{ADAPTER}}).
// Says which user a checked identity is. One linked before is its user, whatever e-mail it brings.
// A new one joins the user of its e-mail by itself only when the provider answers for that mailbox:
// Google for @gmail.com and for a Workspace account (hd). Anything else says "verified" about a day
// in the past, and an address changes hands, so the person proves it with a code first
// (`confirm: "email"`). An identity with no verified e-mail asks for one (`confirm: "address"`).
import { NO_PASSWORD, claimEmail, createUser, fail, normalizeEmail, nowSeconds, sameText, userByEmail, userById } from "../lib/lib.mjs";
import { linkIdentity, linkedUserId, openSocialPending } from "../lib/social.mjs";
import { UNSCOPED } from "../lib/tenancy.mjs";

/** The person in the id_token jwt/verify@1 accepted, or in the profile the exchange step read. */
function personOf(input) {
  const claims = input.claims;
  if (input.profile) return input.profile;
  if (!claims || typeof claims.sub !== "string" || !claims.sub || claims.iss !== input.issuer || !input.nonce || !sameText(claims.nonce ?? "", input.nonce)) {
    fail("invalid_identity", "The provider's answer is not for this sign-in.");
  }
  return {
    sub: claims.sub, email: claims.email, hd: claims.hd ?? null,
    emailVerified: claims.email_verified === true || claims.email_verified === "true",
  };
}

const answersFor = (provider, email, hd) => provider === "google" && (email.endsWith("@gmail.com") || (typeof hd === "string" && hd !== ""));

export default async function execute(input, ctx) {
  const { provider, issuer } = input;
  const person = personOf(input);
  const subject = String(person.sub);
  const answer = (user, more = {}) => ({ userId: user.id, email: user.email, created: false, linked: false, confirm: null, pendingToken: null, ...more });
  const known = await linkedUserId(ctx, issuer, subject);
  if (known) {
    const user = await userById(ctx, known);
    if (!user) fail("unknown_user", "The user of this account is gone.");
    return answer(user);
  }
  const email = person.emailVerified === true ? normalizeEmail(person.email) : null;
  const hold = async (confirm) => ({
    userId: null, email, created: false, linked: false, confirm,
    pendingToken: await openSocialPending(ctx, { provider, issuer, subject, email, returnTo: input.returnTo ?? null }),
  });
  if (!email) return hold("address");
  const vouched = answersFor(provider, email, person.hd);
  let user = await userByEmail(ctx, email, UNSCOPED);
  let created = false;
  if (!user) {
    if (input.allowSignup === false) fail("unknown_user", "No user has this e-mail.");
    ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", UNSCOPED));
  }
  // `created` is false too when somebody made this user a moment ago: then it is not ours to join.
  if (!created) {
    if (!vouched) return hold("email");
    await claimEmail(ctx, user, nowSeconds(ctx));
  }
  await linkIdentity(ctx, { issuer, subject, email }, user);
  return answer(user, { created, linked: true });
}
