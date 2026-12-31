// Official @blok/auth refresh (adapter: {{ADAPTER}}).
// Exchanges a refresh token for a new access token and a new refresh token. Each refresh token
// works once: presenting a spent one again (a stolen or replayed token) more than
// REUSE_GRACE_SECONDS after its use ends its whole session.
// A session never outlives the 30 days it got at sign-in.
// The session's live token stays in one row, which each refresh gives a new hash: whatever ends the
// session at that moment waits for that row, finds the new token in it and ends that one.
import { ACCESS_TTL_SECONDS, accessToken, fail, newSecret, nowSeconds, scopeOf, sha256, userById } from "../lib/lib.mjs";

const REUSE_GRACE_SECONDS = 10;

export default async function execute(input, ctx) {
  const presented = String(input.refreshToken || "");
  if (!presented.startsWith("rt_")) fail("invalid_refresh_token", "Sign in again.");
  const scope = scopeOf(input);
  const now = nowSeconds(ctx);
  const hash = sha256(presented);
  const { rows } = await ctx.sql(
    `SELECT family_id, user_id, expires_at, used_at, created_at FROM blok_auth_refresh_tokens WHERE token_hash = $1${scope.owner("user_id", 2)}`,
    [hash, ...scope.params],
  );
  const old = rows[0];
  const user = old && (await userById(ctx, old.user_id, scope));
  if (!user) fail("invalid_refresh_token", "Sign in again.");
  const refreshToken = newSecret("rt_");
  try {
    await ctx.sql([
      {
        // Of two refreshes racing on any replicas, exactly one finds the old hash. A session with a
        // token already ended is over, also when an older release left another of its tokens live.
        sql: `UPDATE blok_auth_refresh_tokens SET token_hash = $1, created_at = $2
          WHERE token_hash = $3 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > $2
            AND NOT EXISTS (SELECT 1 FROM blok_auth_refresh_tokens ended WHERE ended.family_id = $4 AND ended.revoked_at IS NOT NULL)`,
        params: [sha256(refreshToken), now, hash, old.family_id],
        expect: { rows: 1 },
      },
      {
        // The spent token is kept, to know it when it comes back.
        sql: "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, used_at, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
        params: [hash, old.family_id, old.user_id, Number(old.expires_at), now, Number(old.created_at)],
      },
    ]);
  } catch (err) {
    if (err?.code !== "sql_expect_failed") throw err;
    // Two tabs refreshing at once spend the same token: within the grace the loser is only refused.
    if (old.used_at != null && now - Number(old.used_at) > REUSE_GRACE_SECONDS) {
      await ctx.sql(
        "UPDATE blok_auth_refresh_tokens SET revoked_at = $1 WHERE family_id = $2 AND revoked_at IS NULL",
        [now, old.family_id],
      );
    }
    fail("invalid_refresh_token", "Sign in again.");
  }
  return { userId: user.id, token: accessToken(ctx, user, now, old.family_id), expiresIn: ACCESS_TTL_SECONDS, refreshToken };
}
