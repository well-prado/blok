// Official @blok/auth sign-in with a provider, step one (adapter: {{ADAPTER}}).
// Starts an authorization code flow with the `oidc` connection's provider: a random state and a
// random flow token for this browser (the workflow puts it in an HttpOnly cookie), the PKCE
// verifier and the nonce derived from both (never stored), and a row holding only their hashes
// that its callback spends once within 10 minutes. Answers the provider's URL to send the browser to.
import { randomBytes } from "node:crypto";
import { nowSeconds, sha256 } from "../lib/lib.mjs";
import { FLOW_TTL_SECONDS, authorizeUrl, endpoints, oidcNonce, pkceVerifier, providerConfig } from "../lib/oauth.mjs";

export default async function execute(input, ctx) {
  const cfg = await endpoints(providerConfig(ctx.connections?.oidc));
  const state = randomBytes(32).toString("base64url");
  const flowToken = randomBytes(32).toString("base64url");
  const nonce = oidcNonce(flowToken, state);
  const url = authorizeUrl(cfg, state, pkceVerifier(flowToken, state), nonce, input.prompt ?? null);
  const now = nowSeconds(ctx);
  await ctx.sql("DELETE FROM blok_auth_oauth_flows WHERE expires_at < $1", [now - 3600]);
  await ctx.sql(
    "INSERT INTO blok_auth_oauth_flows (state_hash, flow_hash, nonce_hash, provider, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
    [sha256(state), sha256(flowToken), sha256(nonce), cfg.name, now + FLOW_TTL_SECONDS, now],
  );
  return { url, flowToken, provider: cfg.name, expiresAt: now + FLOW_TTL_SECONDS };
}
