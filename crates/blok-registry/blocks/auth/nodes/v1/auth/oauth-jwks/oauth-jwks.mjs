// Official @blok/auth OpenID Connect provider, JWKS (adapter: {{ADAPTER}}).
// The public keys a verifier may meet (RFC 7517): the next key (published a day before it signs),
// the current one and retired ones still inside their margin. A fresh app makes its first key here.
import { nowSeconds } from "../lib/lib.mjs";
import { oauthConfig, publishedKeys, signingKey } from "../lib/oauth.mjs";

export default async function execute(_input, ctx) {
  const cfg = oauthConfig(ctx);
  const now = nowSeconds(ctx);
  await signingKey(ctx, cfg, now);
  return { keys: await publishedKeys(ctx, now) };
}
