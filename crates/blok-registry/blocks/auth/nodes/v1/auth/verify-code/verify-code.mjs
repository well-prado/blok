// Official @blok/auth login by code, second half (adapter: {{ADAPTER}}).
// Checks a code typed back against the e-mail's live code: each try spends one of its attempts
// first (so parallel guesses cannot exceed the budget), the hash is compared in constant time,
// and a right code is spent in a guarded update, so it works once. A wrong, expired, spent or
// missing code all answer `invalid_code`. Answers the verified e-mail for auth/issue-session@1.
import { fail, normalizeEmail, nowSeconds, sameText, scopeOf, sha256 } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const email = normalizeEmail(input.email);
  const code = String(input.code ?? "").trim();
  if (!email || !/^[0-9]{4,10}$/.test(code)) fail("invalid_code", "The code is wrong or expired.");
  const now = nowSeconds(ctx);
  const live = (
    await ctx.sql(
      `SELECT id, code_hash FROM blok_auth_codes WHERE email = $1 AND used_at IS NULL AND expires_at > $2${scope.and(3)} ORDER BY created_at DESC LIMIT 1`,
      [email, now, ...scope.params],
    )
  ).rows[0];
  if (!live) fail("invalid_code", "The code is wrong or expired.");
  const { rowsAffected: tried } = await ctx.sql(
    "UPDATE blok_auth_codes SET attempts = attempts + 1 WHERE id = $1 AND used_at IS NULL AND attempts < max_attempts",
    [live.id],
  );
  if (tried !== 1) fail("invalid_code", "The code is wrong or expired.");
  if (!sameText(sha256(`${live.id}:${email}:${code}`), live.code_hash)) {
    fail("invalid_code", "The code is wrong or expired.");
  }
  const { rowsAffected: spent } = await ctx.sql(
    "UPDATE blok_auth_codes SET used_at = $1 WHERE id = $2 AND used_at IS NULL",
    [now, live.id],
  );
  if (spent !== 1) fail("invalid_code", "The code is wrong or expired.");
  return { email, challengeId: live.id };
}
