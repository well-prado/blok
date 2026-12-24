// Official @blok/auth OpenID Connect sign-in, step 1 (adapter: {{ADAPTER}}).
// Builds the provider's authorization URL (authorization code flow with PKCE S256, a state and a
// nonce), and keeps the state's hash, the code verifier and the nonce for ten minutes, for
// auth/oidc-exchange@1 to spend once, with the provider it went to (`provider`, default the plain
// fields of the oidc connection), so the callback trades the code with the same one. Send the
// browser to `url`.
import { randomBytes } from "node:crypto";
import { base64url, discover, fail, nowSeconds, oidcConfig, pkceChallenge, scopeOf, sha256 } from "../lib/lib.mjs";

const STATE_TTL_SECONDS = 10 * 60;

/** A path of this site to come back to (`/app?x=1`), never another origin (`//evil`, `https:`). */
function localPath(value) {
  if (value == null || value === "") return null;
  const path = String(value);
  if (!path.startsWith("/") || path.startsWith("//") || path.startsWith("/\\") || path.length > 512) {
    fail("invalid_input", "returnTo must be a path of this site, starting with a single /.");
  }
  return path;
}

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const cfg = oidcConfig(ctx, input.provider);
  const returnTo = localPath(input.returnTo);
  const meta = await discover(cfg, ctx?.now);
  const state = base64url(randomBytes(32));
  const nonce = base64url(randomBytes(24));
  const verifier = base64url(randomBytes(48));
  const now = nowSeconds(ctx);
  await ctx.sql(
    `INSERT INTO blok_auth_oidc_states (state_hash, issuer, provider, code_verifier, nonce, return_to, expires_at, created_at${scope.column}) VALUES ($1, $2, $3, $4, $5, $6, $7, $8${scope.value(9)})`,
    [sha256(state), cfg.issuer, cfg.provider, verifier, nonce, returnTo, now + STATE_TTL_SECONDS, now, ...scope.params],
  );
  const url = new URL(meta.authorization_endpoint);
  const params = {
    response_type: "code", client_id: cfg.clientId, redirect_uri: cfg.redirectUri, scope: cfg.scopes,
    state, nonce, code_challenge: pkceChallenge(verifier), code_challenge_method: "S256",
  };
  for (const [name, value] of Object.entries(params)) url.searchParams.set(name, value);
  return { url: url.href, state, expiresIn: STATE_TTL_SECONDS };
}
