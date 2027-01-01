// Official @blok/auth sign-in with Google, GitHub or Apple, step 1 (adapter: {{ADAPTER}}).
// Builds the address to send the browser to (authorization code flow, PKCE S256, a state and a
// nonce) and keeps the state's hash, the verifier and the nonce for ten minutes, for
// auth/social-exchange@1 to spend once. The way back is always this app's own address.
import { randomBytes } from "node:crypto";
import { base64url, nowSeconds, pkceChallenge, sha256 } from "../lib/lib.mjs";
import { returnPath, socialConfig, stateProvider } from "../lib/social.mjs";

const STATE_TTL_SECONDS = 10 * 60;

export default async function execute(input, ctx) {
  const cfg = socialConfig(ctx, input);
  const returnTo = returnPath(input.returnTo);
  const state = base64url(randomBytes(32));
  const nonce = base64url(randomBytes(24));
  const verifier = base64url(randomBytes(48));
  const now = nowSeconds(ctx);
  await ctx.sql(
    "INSERT INTO blok_auth_oidc_states (state_hash, issuer, provider, code_verifier, nonce, return_to, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    [sha256(state), cfg.authority, stateProvider(cfg), verifier, nonce, returnTo, now + STATE_TTL_SECONDS, now],
  );
  const url = new URL(cfg.authorize);
  const params = {
    response_type: "code", client_id: cfg.clientId, redirect_uri: cfg.redirectUri, scope: cfg.scopes,
    state, nonce, code_challenge: pkceChallenge(verifier), code_challenge_method: "S256", ...cfg.extra,
    ...(cfg.mode === "test" ? { provider: cfg.name } : {}),
  };
  for (const [name, value] of Object.entries(params)) url.searchParams.set(name, value);
  return { url: url.href, state, mode: cfg.mode, expiresIn: STATE_TTL_SECONDS };
}
