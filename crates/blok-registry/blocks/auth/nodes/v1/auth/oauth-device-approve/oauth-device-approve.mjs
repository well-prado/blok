// Official @blok/auth OpenID Connect provider, device approval (adapter: {{ADAPTER}}).
// A person signed in to this app looks up a device's user code (decision null) and approves or
// denies it. An approval from another network than the device's must be confirmed
// (`other_network` until confirmOtherNetwork is true): the device-code phishing pattern.
import { claimedJustNow, fail, nowSeconds } from "../lib/lib.mjs";
import { clientById, normalizeUserCode, oauthConfig } from "../lib/oauth.mjs";

export default async function execute(input, ctx) {
  oauthConfig(ctx);
  if (!input.subject) fail("unauthenticated", "Sign in to approve a device.");
  const userCode = normalizeUserCode(input.userCode);
  const now = nowSeconds(ctx);
  const row = userCode
    ? (await ctx.sql("SELECT client_id, scope, requester_ip, status, expires_at FROM blok_oauth_devices WHERE user_code = $1", [userCode])).rows[0]
    : null;
  if (!row || row.status !== "pending" || Number(row.expires_at) <= now) {
    fail("invalid_user_code", "This code is unknown, expired or was already used: start again on the device.");
  }
  const client = await clientById(ctx, row.client_id);
  if (!client) fail("invalid_user_code", "The app that asked was removed.");
  const otherNetwork = Boolean(row.requester_ip && input.ip && row.requester_ip !== input.ip);
  const answer = (status) => ({ status, userCode, clientId: client.client_id, clientName: client.name, scope: row.scope, otherNetwork });
  if (input.decision == null || input.decision === "") return answer("pending");
  if (input.decision !== "approve" && input.decision !== "deny") fail("invalid_input", "decision is approve or deny.");
  if (input.decision === "approve" && otherNetwork && input.confirmOtherNetwork !== true) {
    fail("other_network", "This code was asked for from another network: approve only a device you are using now.");
  }
  // A session from before the person proved the e-mail is over, though its access token still works.
  if (input.decision === "approve" && (await claimedJustNow(ctx, String(input.subject), now, input.sessionId))) {
    fail("unauthenticated", "This account was just confirmed by e-mail; sign in again to approve a device.");
  }
  const status = input.decision === "approve" ? "approved" : "denied";
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_oauth_devices SET status = $1, user_id = $2, auth_time = $3 WHERE user_code = $4 AND status = 'pending' AND expires_at > $3",
    [status, String(input.subject), now, userCode],
  );
  if (rowsAffected !== 1) fail("invalid_user_code", "This code was just used.");
  return answer(status);
}
