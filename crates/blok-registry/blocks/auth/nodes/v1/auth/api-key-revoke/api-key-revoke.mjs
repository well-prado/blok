// Official @blok/auth API key revocation (adapter: {{ADAPTER}}).
// Revokes one of the user's own keys; revoking it again answers the same. Another user's key, or
// none, answers `not_found`.
import { fail, nowSeconds } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  const keyId = String(input.keyId ?? "");
  await ctx.sql(
    "UPDATE blok_auth_api_keys SET revoked_at = $1 WHERE id = $2 AND user_id = $3 AND revoked_at IS NULL",
    [nowSeconds(ctx), keyId, userId],
  );
  const row = (
    await ctx.sql("SELECT revoked_at FROM blok_auth_api_keys WHERE id = $1 AND user_id = $2", [keyId, userId])
  ).rows[0];
  if (!row) fail("not_found", "None of your API keys has this id.");
  return { keyId, revoked: true, revokedAt: Number(row.revoked_at) };
}
