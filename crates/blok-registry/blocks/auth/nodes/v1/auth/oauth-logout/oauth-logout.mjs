// Official @blok/auth OpenID Connect provider, RP-initiated logout 1.0 (adapter: {{ADAPTER}}).
// Checks id_token_hint (signed here; it may have expired) and the post_logout_redirect_uri its
// client registered, revokes that client's refresh tokens for the user, and answers where to send
// the browser; the workflow clears this app's session cookie.
import { fail, nowSeconds } from "../lib/lib.mjs";
import { clientById, oauthConfig, verifyJwt } from "../lib/oauth.mjs";

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const now = nowSeconds(ctx);
  let claims = null;
  if (input.idTokenHint) {
    claims = await verifyJwt(ctx, cfg, input.idTokenHint, now, { allowExpired: true });
    if (!claims) fail("invalid_request", "id_token_hint is not a token this provider signed.");
  }
  const clientId = input.clientId || (typeof claims?.aud === "string" ? claims.aud : null);
  if (claims && input.clientId && claims.aud !== input.clientId) fail("invalid_request", "client_id is not the id_token_hint's audience.");
  const client = clientId ? await clientById(ctx, clientId) : null;
  let location = "/";
  if (input.postLogoutRedirectUri) {
    if (!client || !client.post_logout_redirect_uris.includes(String(input.postLogoutRedirectUri))) {
      fail("invalid_request", "post_logout_redirect_uri is not one this client registered.");
    }
    const url = new URL(String(input.postLogoutRedirectUri));
    if (input.state) url.searchParams.set("state", String(input.state));
    location = url.href;
  }
  const userId = claims?.sub ?? input.subject ?? null;
  let revoked = 0;
  if (userId && client) {
    ({ rowsAffected: revoked } = await ctx.sql(
      "UPDATE blok_oauth_refresh_tokens SET revoked_at = $1 WHERE user_id = $2 AND client_id = $3 AND revoked_at IS NULL",
      [now, String(userId), client.client_id],
    ));
  }
  return { location, revoked };
}
