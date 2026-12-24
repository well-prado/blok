// Official @blok/auth login by code, first half (adapter: {{ADAPTER}}).
// Makes a one-time numeric code for an e-mail and keeps only its SHA-256 (salted by the row id),
// with an expiry and an attempt budget. A newer code spends the older ones of that e-mail, so a
// guesser never has more than one live code to aim at. The code leaves in `secret` (a name the
// logs and the Studio redact) for the workflow to deliver; it is never stored.
import { randomInt } from "node:crypto";
import { fail, newId, normalizeEmail, nowSeconds, scopeOf, sha256 } from "../lib/lib.mjs";

export const codeHash = (id, email, code) => sha256(`${id}:${email}:${code}`);

export default async function execute(input, ctx) {
  const scope = scopeOf(input);
  const email = normalizeEmail(input.email);
  if (!email) fail("invalid_input", "A valid e-mail address is required.");
  const digits = Number(input.digits ?? 6);
  const ttl = Number(input.ttlSeconds ?? 600);
  const maxAttempts = Number(input.maxAttempts ?? 5);
  const okDigits = Number.isInteger(digits) && digits >= 6 && digits <= 10;
  const okTtl = Number.isInteger(ttl) && ttl >= 60 && ttl <= 3600;
  const okAttempts = Number.isInteger(maxAttempts) && maxAttempts >= 1 && maxAttempts <= 10;
  if (!okDigits || !okTtl || !okAttempts) fail("invalid_input", "digits 6-10, ttlSeconds 60-3600, maxAttempts 1-10.");
  let code = "";
  for (let i = 0; i < digits; i += 1) code += String(randomInt(10));
  const id = newId("lc_");
  const now = nowSeconds(ctx);
  await ctx.sql([
    {
      sql: `UPDATE blok_auth_codes SET used_at = $1 WHERE email = $2 AND used_at IS NULL${scope.and(3)}`,
      params: [now, email, ...scope.params],
    },
    {
      sql: `INSERT INTO blok_auth_codes (id, email, code_hash, attempts, max_attempts, expires_at, created_at${scope.column}) VALUES ($1, $2, $3, 0, $4, $5, $6${scope.value(7)})`,
      params: [id, email, codeHash(id, email, code), maxAttempts, now + ttl, now, ...scope.params],
    },
  ]);
  return { challengeId: id, email, secret: code, expiresAt: now + ttl, expiresIn: ttl };
}
