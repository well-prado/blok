// Official @blok/auth OpenID Connect sign-in, step 2 (adapter: {{ADAPTER}}).
// Takes the provider's redirect back (`code`, `state`): finds the live state auth/oidc-start@1
// kept and the provider it went to, trades the code at the token endpoint with the PKCE verifier
// (client_secret_basic with a clientSecret, else a public client), then spends the state (a
// guarded update: one callback wins) and answers the id_token with the provider's JWKS, for
// jwt/verify@1 to check and auth/oidc-link@1 to map to a user.
import { TENANT_COLUMN, discover, fail, nowSeconds, oidcConfig, oidcJson, sha256, tenantOf } from "../lib/lib.mjs";

async function tokens(cfg, meta, code, verifier) {
  const form = new URLSearchParams({
    grant_type: "authorization_code", code, redirect_uri: cfg.redirectUri, code_verifier: verifier, client_id: cfg.clientId,
  });
  const headers = { "content-type": "application/x-www-form-urlencoded", accept: "application/json" };
  const methods = meta.token_endpoint_auth_methods_supported ?? ["client_secret_basic"];
  if (cfg.clientSecret && methods.includes("client_secret_basic")) {
    const id = encodeURIComponent(cfg.clientId);
    headers.authorization = `Basic ${Buffer.from(`${id}:${encodeURIComponent(cfg.clientSecret)}`).toString("base64")}`;
  } else if (cfg.clientSecret) {
    form.set("client_secret", cfg.clientSecret);
  }
  return oidcJson(meta.token_endpoint, { method: "POST", headers, body: form.toString() });
}

export default async function execute(input, ctx) {
  if (input.error) fail("oidc_refused", `The identity provider answered ${String(input.error).slice(0, 100)}.`);
  const code = String(input.code ?? "");
  const stateHash = sha256(String(input.state ?? ""));
  const now = nowSeconds(ctx);
  const row = (
    await ctx.sql(
      `SELECT issuer, provider, code_verifier, nonce, return_to${TENANT_COLUMN} FROM blok_auth_oidc_states WHERE state_hash = $1 AND used_at IS NULL AND expires_at > $2`,
      [stateHash, now],
    )
  ).rows[0];
  if (!row || !code) fail("invalid_state", "This sign-in expired or was already used; start again.");
  // The provider the sign-in started with (null: a state kept before auth 3.2, the default one).
  const cfg = oidcConfig(ctx, row.provider);
  if (row.issuer !== cfg.issuer) fail("invalid_state", "This sign-in started with another provider; start again.");
  const meta = await discover(cfg, ctx?.now);
  const answer = await tokens(cfg, meta, code, row.code_verifier);
  if (typeof answer.id_token !== "string") fail("oidc_refused", "The identity provider answered no id_token.");
  const jwks = await oidcJson(meta.jwks_uri);
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_oidc_states SET used_at = $1 WHERE state_hash = $2 AND used_at IS NULL",
    [now, stateHash],
  );
  if (rowsAffected !== 1) fail("invalid_state", "This sign-in was already used; start again.");
  return {
    idToken: answer.id_token, jwks, issuer: cfg.issuer, clientId: cfg.clientId, provider: cfg.provider, nonce: row.nonce,
    returnTo: row.return_to ?? null, ...tenantOf(row),
  };
}
