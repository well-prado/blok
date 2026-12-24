// Official @blok/auth refresh (adapter: {{ADAPTER}}).
// Exchanges a refresh token for a new access token and a new refresh token. Each refresh token
// works once: presenting a spent one again (a stolen or replayed token) more than
// REUSE_GRACE_SECONDS after its use ends its whole session.
// A session never outlives the 30 days it got at sign-in.
import { fail, nowSeconds, openSession, scopeOf, sha256, userById } from "../lib/lib.mjs";

const REUSE_GRACE_SECONDS = 10;

export default async function execute(input, ctx) {
  const presented = String(input.refreshToken || "");
  if (!presented.startsWith("rt_")) fail("invalid_refresh_token", "Sign in again.");
  const scope = scopeOf(input);
  const now = nowSeconds(ctx);
  const hash = sha256(presented);
  // Spends the token: of two refreshes racing on any replicas, exactly one wins.
  const { rowsAffected } = await ctx.sql(
    `UPDATE blok_auth_refresh_tokens SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > $1${scope.owner("user_id", 3)}`,
    [now, hash, ...scope.params],
  );
  const { rows } = await ctx.sql(
    `SELECT family_id, user_id, expires_at, used_at FROM blok_auth_refresh_tokens WHERE token_hash = $1${scope.owner("user_id", 2)}`,
    [hash, ...scope.params],
  );
  const spent = rows[0];
  if (rowsAffected !== 1) {
    // Two tabs refreshing at once spend the same token: within the grace the loser is only refused.
    if (spent && spent.used_at != null && now - Number(spent.used_at) > REUSE_GRACE_SECONDS) {
      await ctx.sql(
        "UPDATE blok_auth_refresh_tokens SET revoked_at = $1 WHERE family_id = $2 AND revoked_at IS NULL",
        [now, spent.family_id],
      );
    }
    fail("invalid_refresh_token", "Sign in again.");
  }
  const user = await userById(ctx, spent.user_id, scope);
  if (!user) fail("invalid_refresh_token", "Sign in again.");
  return openSession(ctx, user, spent.family_id, Number(spent.expires_at), now);
}
