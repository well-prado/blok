// Official @blok/auth OpenID Connect provider, token endpoint (adapter: {{ADAPTER}}).
// Authenticates the client (client_secret_basic, client_secret_post, or a public client by
// client_id) and answers RFC 6749 §5.1 for three grants: authorization_code (the code once, its
// redirect_uri and PKCE S256 verifier; a code used twice revokes what it gave), refresh_token
// (single use, rotated; a spent one replayed revokes its family) and the device code (RFC 8628:
// authorization_pending, slow_down, access_denied, expired_token). Errors use OAuth's codes.
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import {
  DEVICE_INTERVAL_SECONDS, authenticateClient, grantUser, issueTokens, knownScopes, oauthConfig, pkceS256, revokeFamily, spendRefresh,
} from "../lib/oauth.mjs";

const DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code";

async function byCode(ctx, cfg, client, input, now) {
  if (!input.code || !input.codeVerifier) fail("invalid_request", "code and code_verifier are required.");
  const hash = sha256(String(input.code));
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_oauth_codes SET used_at = $1 WHERE code_hash = $2 AND used_at IS NULL AND expires_at > $1",
    [now, hash],
  );
  const row = (
    await ctx.sql("SELECT client_id, user_id, redirect_uri, code_challenge, nonce, scope, auth_time, used_at FROM blok_oauth_codes WHERE code_hash = $1", [hash])
  ).rows[0];
  if (rowsAffected !== 1) {
    // A code presented twice: what the first use gave is revoked too (RFC 6749 §4.1.2).
    if (row && row.used_at != null) {
      await ctx.sql("UPDATE blok_oauth_refresh_tokens SET revoked_at = $1 WHERE code_hash = $2 AND revoked_at IS NULL", [now, hash]);
    }
    fail("invalid_grant", "The code is unknown, expired or was already used.");
  }
  if (row.client_id !== client.client_id) fail("invalid_grant", "The code was issued to another client.");
  if (row.redirect_uri !== String(input.redirectUri ?? "")) fail("invalid_grant", "redirect_uri differs from the authorization request's.");
  if (pkceS256(input.codeVerifier) !== row.code_challenge) fail("invalid_grant", "code_verifier does not match the code_challenge.");
  const user = await grantUser(ctx, row.user_id);
  const scopes = knownScopes(row.scope);
  return issueTokens(ctx, cfg, { client, user, scopes, nonce: row.nonce, authTime: Number(row.auth_time), codeHash: hash }, now);
}

async function byRefresh(ctx, cfg, client, input, now) {
  if (!input.refreshToken) fail("invalid_request", "refresh_token is required.");
  const row = await spendRefresh(ctx, client, input.refreshToken, now);
  const granted = knownScopes(row.scope);
  // A refresh may narrow the scope, never widen it (RFC 6749 §6).
  const asked = input.scope ? knownScopes(input.scope) : granted;
  if (asked.some((s) => !granted.includes(s))) fail("invalid_scope", "A refresh cannot add scopes.");
  const user = await grantUser(ctx, row.user_id);
  return issueTokens(ctx, cfg, {
    client, user, scopes: asked, authTime: Number(row.auth_time), familyId: row.family_id, sessionEndsAt: Number(row.expires_at), spent: row,
  }, now);
}

async function byDevice(ctx, cfg, client, input, now) {
  if (!input.deviceCode) fail("invalid_request", "device_code is required.");
  const hash = sha256(String(input.deviceCode));
  const row = (
    await ctx.sql("SELECT client_id, scope, status, user_id, auth_time, last_polled_at, expires_at FROM blok_oauth_devices WHERE device_code_hash = $1", [hash])
  ).rows[0];
  if (!row || row.client_id !== client.client_id) fail("invalid_grant", "Unknown device_code.");
  if (row.status === "spent") fail("invalid_grant", "This device_code was already exchanged.");
  if (Number(row.expires_at) <= now) fail("expired_token", "The device code expired: start again.");
  if (row.status === "denied") fail("access_denied", "The person refused.");
  if (row.status === "pending") {
    const tooSoon = row.last_polled_at != null && now - Number(row.last_polled_at) < DEVICE_INTERVAL_SECONDS;
    await ctx.sql("UPDATE blok_oauth_devices SET last_polled_at = $1 WHERE device_code_hash = $2", [now, hash]);
    if (tooSoon) fail("slow_down", `Poll every ${DEVICE_INTERVAL_SECONDS + 5} seconds.`);
    fail("authorization_pending", "Waiting for the person to approve.");
  }
  // Approved: spent once, so of two polls racing only one gets tokens.
  const { rowsAffected } = await ctx.sql("UPDATE blok_oauth_devices SET status = 'spent' WHERE device_code_hash = $1 AND status = 'approved'", [hash]);
  if (rowsAffected !== 1) fail("invalid_grant", "This device_code was already exchanged.");
  const user = await grantUser(ctx, row.user_id);
  return issueTokens(ctx, cfg, { client, user, scopes: knownScopes(row.scope), authTime: Number(row.auth_time) }, now);
}

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const client = await authenticateClient(ctx, input);
  const grant = String(input.grantType ?? "");
  if (!["authorization_code", "refresh_token", DEVICE_GRANT].includes(grant)) {
    fail("unsupported_grant_type", "grant_type must be authorization_code, refresh_token or the device code.");
  }
  if (!client.grant_types.includes(grant)) fail("unauthorized_client", `This client may not use ${grant}.`);
  const now = nowSeconds(ctx);
  if (grant === "authorization_code") return byCode(ctx, cfg, client, input, now);
  if (grant === "refresh_token") return byRefresh(ctx, cfg, client, input, now);
  return byDevice(ctx, cfg, client, input, now);
}
