// Official @blok/auth API key check (adapter: {{ADAPTER}}).
// Finds a key by its SHA-256 and answers its owner and scopes, unless it is revoked or expired.
// Records when it was last used (at most once a minute per key).
import { fail, nowSeconds, scopeOf, sha256 } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const apiKey = String(input.apiKey ?? "").replace(/^Bearer\s+/i, "").trim();
  if (!/^bk_[0-9a-f]{12}_[A-Za-z0-9_-]{20,}$/.test(apiKey)) fail("invalid_api_key", "Invalid API key.");
  const now = nowSeconds(ctx);
  const row = (
    await ctx.sql(
      `SELECT id, user_id, name, scopes, expires_at, revoked_at, last_used_at FROM blok_auth_api_keys WHERE key_hash = $1${scope.owner("user_id", 2)}`,
      [sha256(apiKey), ...scope.params],
    )
  ).rows[0];
  if (!row || row.revoked_at != null || (row.expires_at != null && Number(row.expires_at) <= now)) {
    fail("invalid_api_key", "Invalid API key.");
  }
  if (row.last_used_at == null || now - Number(row.last_used_at) >= 60) {
    await ctx.sql("UPDATE blok_auth_api_keys SET last_used_at = $1 WHERE id = $2", [now, row.id]);
  }
  return { userId: row.user_id, keyId: row.id, name: row.name, scopes: JSON.parse(row.scopes) };
}
