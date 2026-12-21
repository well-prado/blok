// Official @blok/auth OpenID Connect provider, userinfo (adapter: {{ADAPTER}}).
// Reads `Authorization: Bearer <access token>` (one this provider signed, typ at+jwt, not
// expired) and answers the claims its scope allows (OIDC Core §5.3).
import { NO_PASSWORD, fail, nowSeconds, userById } from "../lib/lib.mjs";
import { knownScopes, oauthConfig, verifyJwt } from "../lib/oauth.mjs";

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const m = /^Bearer\s+(\S+)\s*$/i.exec(String(input.authorization ?? ""));
  if (!m) fail("invalid_token", "Send the access token as Authorization: Bearer.");
  const claims = await verifyJwt(ctx, cfg, m[1], nowSeconds(ctx), { typ: "at+jwt" });
  if (!claims) fail("invalid_token", "The access token is invalid or expired.");
  const scopes = knownScopes(claims.scope);
  if (!scopes.includes("openid")) fail("insufficient_scope", "This token was not granted the openid scope.");
  const user = await userById(ctx, claims.sub);
  if (!user) fail("invalid_token", "The user of this token no longer exists.");
  const out = { sub: user.id };
  if (scopes.includes("email")) {
    out.email = user.email;
    out.email_verified = cfg.emailsVerified || user.password_hash === NO_PASSWORD;
  }
  return out;
}
