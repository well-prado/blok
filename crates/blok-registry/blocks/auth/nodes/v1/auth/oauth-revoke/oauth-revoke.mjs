// Official @blok/auth OpenID Connect provider, token revocation (RFC 7009; adapter: {{ADAPTER}}).
// A client revokes one of its refresh tokens, and with it the token's family. An unknown token or
// another client's is answered the same way (200), so the endpoint says nothing about tokens.
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import { authenticateClient, oauthConfig, revokeFamily } from "../lib/oauth.mjs";

export default async function execute(input, ctx) {
  oauthConfig(ctx);
  const client = await authenticateClient(ctx, input);
  if (!input.token) fail("invalid_request", "token is required.");
  const row = (
    await ctx.sql("SELECT family_id, client_id FROM blok_oauth_refresh_tokens WHERE token_hash = $1", [sha256(String(input.token))])
  ).rows[0];
  if (row && row.client_id === client.client_id) {
    await revokeFamily(ctx, row.family_id, nowSeconds(ctx));
    return { revoked: true };
  }
  return { revoked: false };
}
