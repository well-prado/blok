// Official @blok/auth sign-in with a provider, step two (adapter: {{ADAPTER}}).
// The callback: spends the sign-in's row once (the state must be one this app made for the
// `oidc` connection's provider, unexpired, unused, and started in this browser: its flow token),
// trades the code for tokens with the PKCE verifier, checks the id_token (OpenID Connect: JWKS
// signature, iss, aud, azp, exp, iat, nonce) and answers who signed in, never the provider's tokens.
// It is the place to swap in another provider's node: auth/oauth-link@1 needs only
// {provider, subject, email, emailVerified}.
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import { endpoints, exchangeCode, identity, oidcNonce, pkceVerifier, providerConfig } from "../lib/oauth.mjs";

const TOKEN = /^[A-Za-z0-9_-]{43}$/;

async function spendFlow(ctx, cfg, state, flowToken, now) {
  if (!TOKEN.test(state) || !TOKEN.test(flowToken)) fail("invalid_state", "This sign-in was not started in this browser; start again.");
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_oauth_flows SET used_at = $1 WHERE state_hash = $2 AND flow_hash = $3 AND provider = $4 AND used_at IS NULL AND expires_at > $1",
    [now, sha256(state), sha256(flowToken), cfg.name],
  );
  if (rowsAffected !== 1) fail("invalid_state", "This sign-in expired, was used already or was started in another browser; start again.");
}

export default async function execute(input, ctx) {
  const cfg = providerConfig(ctx.connections?.oidc);
  const code = String(input.code ?? "");
  if (code === "" || code.length > 4096) fail("invalid_input", "The provider sent no code.");
  const state = String(input.state ?? "");
  const flowToken = String(input.flowToken ?? "");
  const now = nowSeconds(ctx);
  await spendFlow(ctx, cfg, state, flowToken, now);
  const provider = await endpoints(cfg);
  const tokens = await exchangeCode(provider, code, pkceVerifier(flowToken, state));
  return identity(provider, tokens, oidcNonce(flowToken, state), now);
}
