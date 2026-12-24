// Official @blok/auth magic link, second half (adapter: {{ADAPTER}}).
// Spends a link token in one guarded update: it works once and only before it expires. A wrong,
// expired or spent token all answer `invalid_link`. Answers the verified e-mail for
// auth/issue-session@1.
import { fail, nowSeconds, scopeOf, sha256 } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const token = String(input.token ?? "");
  if (!token.startsWith("ml_")) fail("invalid_link", "This link is invalid or expired.");
  const hash = sha256(token);
  const now = nowSeconds(ctx);
  const { rowsAffected } = await ctx.sql(
    `UPDATE blok_auth_magic_links SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL AND expires_at > $1${scope.and(3)}`,
    [now, hash, ...scope.params],
  );
  if (rowsAffected !== 1) fail("invalid_link", "This link is invalid or expired.");
  const row = (await ctx.sql("SELECT email FROM blok_auth_magic_links WHERE token_hash = $1", [hash])).rows[0];
  if (!row) fail("invalid_link", "This link is invalid or expired.");
  return { email: row.email };
}
