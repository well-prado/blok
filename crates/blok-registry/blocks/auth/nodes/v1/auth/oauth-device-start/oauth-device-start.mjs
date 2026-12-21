// Official @blok/auth OpenID Connect provider, device authorization (adapter: {{ADAPTER}}).
// RFC 8628 §3.1-3.2: a device (a CLI) asks for a code; a person signed in to this app approves it
// on the oauth connection's devicePage (default /device). Only the device code's SHA-256 is kept,
// with the address that asked, ten minutes.
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import {
  DEVICE_INTERVAL_SECONDS, DEVICE_TTL_SECONDS, authenticateClient, knownScopes, newDeviceCode, newUserCode, oauthConfig,
} from "../lib/oauth.mjs";

const DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code";

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const client = await authenticateClient(ctx, input);
  if (!client.grant_types.includes(DEVICE_GRANT)) fail("unauthorized_client", "This client may not use the device code.");
  const now = nowSeconds(ctx);
  const deviceCode = newDeviceCode();
  let userCode = null;
  // A user code is unique among live ones: a collision (1 in 20^8) draws again.
  for (let i = 0; i < 3 && userCode === null; i += 1) {
    const candidate = newUserCode();
    await ctx.sql("DELETE FROM blok_oauth_devices WHERE user_code = $1 AND expires_at <= $2", [candidate, now]);
    const { rowsAffected } = await ctx.sql(
      "INSERT INTO blok_oauth_devices (device_code_hash, user_code, client_id, scope, requester_ip, status, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, 'pending', $6, $7) ON CONFLICT DO NOTHING",
      [sha256(deviceCode), candidate, client.client_id, knownScopes(input.scope).join(" "), input.ip ? String(input.ip) : null, now + DEVICE_TTL_SECONDS, now],
    );
    if (rowsAffected === 1) userCode = candidate;
  }
  if (userCode === null) fail("temporarily_unavailable", "Try again.");
  const page = `${cfg.issuer}${cfg.devicePage}`;
  return {
    device_code: deviceCode,
    user_code: userCode,
    verification_uri: page,
    verification_uri_complete: `${page}?user_code=${userCode}`,
    expires_in: DEVICE_TTL_SECONDS,
    interval: DEVICE_INTERVAL_SECONDS,
  };
}
