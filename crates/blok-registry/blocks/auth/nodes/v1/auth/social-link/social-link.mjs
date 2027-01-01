// Official @blok/auth sign-in with Google, GitHub or Apple, step 3 (adapter: {{ADAPTER}}).
// Says which user a checked identity is. One linked before is its user, whatever e-mail it brings.
// A new one makes or joins the user of its e-mail by itself only when the provider answers for that
// mailbox: Google for @gmail.com and for a Workspace account (hd), Apple for
// its own domains, the ones that hide a person's address included. Anything else says "verified" about
// a day in the past, and an address changes hands, so the person proves it with a code first
// (`confirm: "email"`). An identity with no verified e-mail asks for one (`confirm: "address"`). A user
// with two-factor on gives the second factor before anything is linked (`confirm: "totp"`).
import { NO_PASSWORD, claimEmail, confirmedTotp, createUser, fail, normalizeEmail, nowSeconds, sameText, userByEmail, userById } from "../lib/lib.mjs";
import { holdForSecondFactor, linkIdentity, linkedUserId, openSocialPending } from "../lib/social.mjs";
import { UNSCOPED } from "../lib/tenancy.mjs";

/** The person in the id_token jwt/verify@1 accepted, or in the profile the exchange step read. */
function personOf(input) {
  const claims = input.claims;
  if (input.profile) return input.profile;
  if (!claims || typeof claims.sub !== "string" || !claims.sub || claims.iss !== input.issuer || !input.nonce || !sameText(claims.nonce ?? "", input.nonce)) {
    fail("invalid_identity", "The provider's answer is not for this sign-in.");
  }
  return {
    sub: claims.sub, login: null, email: claims.email, hd: claims.hd ?? null,
    emailVerified: claims.email_verified === true || claims.email_verified === "true",
  };
}

const APPLE_MAIL = ["@privaterelay.appleid.com", "@icloud.com", "@me.com", "@mac.com"];

function answersFor(provider, email, hd) {
  if (provider === "google") return email.endsWith("@gmail.com") || (typeof hd === "string" && hd !== "");
  return provider === "apple" && APPLE_MAIL.some((domain) => email.endsWith(domain));
}

export default async function execute(input, ctx) {
  const { provider, issuer } = input;
  const person = personOf(input);
  const email = person.emailVerified === true ? normalizeEmail(person.email) : null;
  const identity = { provider, issuer, subject: String(person.sub), account: person.login ?? email, email, returnTo: input.returnTo };
  const waits = (confirm, pendingToken) => ({ userId: null, email, created: false, linked: false, confirm, pendingToken });
  const enters = (user, more = {}) => ({ userId: user.id, email: user.email, created: false, linked: false, confirm: null, pendingToken: null, ...more });

  const known = await linkedUserId(ctx, issuer, identity.subject);
  if (known) {
    const user = await userById(ctx, known);
    if (!user) fail("unknown_user", "The user of this account is gone.");
    return (await confirmedTotp(ctx, user.id)) ? waits("totp", await holdForSecondFactor(ctx, identity, user.id)) : enters(user);
  }
  if (!email) return waits("address", await openSocialPending(ctx, identity));
  let user = await userByEmail(ctx, email, UNSCOPED);
  if (!user && input.allowSignup === false) fail("unknown_user", "No user has this e-mail.");
  if (!answersFor(provider, email, person.hd)) return waits("email", await openSocialPending(ctx, identity));
  let created = false;
  if (!user) ({ user, created } = await createUser(ctx, email, NO_PASSWORD, "{{ADAPTER}}", UNSCOPED));
  if (await confirmedTotp(ctx, user.id)) return waits("totp", await holdForSecondFactor(ctx, identity, user.id));
  // `created` is false too when somebody made this user a moment ago.
  if (!created) await claimEmail(ctx, user, nowSeconds(ctx));
  await linkIdentity(ctx, identity, user);
  return enters(user, { created, linked: true });
}
