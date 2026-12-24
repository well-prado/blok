// Official @blok/auth magic link, first half (adapter: {{ADAPTER}}).
// Makes a random single-use link token for an e-mail and keeps only its SHA-256 with an expiry.
// The token leaves in `token` (a name the logs and the Studio redact) for the workflow to put in
// a link and deliver; auth/magic-link-verify@1 spends it.
import { fail, newSecret, normalizeEmail, nowSeconds, scopeOf, sha256 } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const email = normalizeEmail(input.email);
  if (!email) fail("invalid_input", "A valid e-mail address is required.");
  const ttl = Number(input.ttlSeconds ?? 900);
  if (!Number.isInteger(ttl) || ttl < 60 || ttl > 86400) fail("invalid_input", "ttlSeconds 60-86400.");
  const token = newSecret("ml_");
  const now = nowSeconds(ctx);
  await ctx.sql(
    `INSERT INTO blok_auth_magic_links (token_hash, email, expires_at, created_at${scope.column}) VALUES ($1, $2, $3, $4${scope.value(5)})`,
    [sha256(token), email, now + ttl, now, ...scope.params],
  );
  return { email, token, expiresAt: now + ttl, expiresIn: ttl };
}
