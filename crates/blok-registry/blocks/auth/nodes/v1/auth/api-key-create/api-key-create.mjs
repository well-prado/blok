// Official @blok/auth API key issuer (adapter: {{ADAPTER}}).
// Makes a key `bk_<prefix>_<secret>` for a user: the whole key is answered once, in `apiKey` (a
// name the logs and the Studio redact); only its SHA-256 and its public prefix are stored.
import { randomBytes } from "node:crypto";
import { CLAIMED_JUST_NOW, claimedJustNow, fail, newId, nowSeconds, sha256, userById } from "../lib/lib.mjs";

const SCOPE = /^[A-Za-z0-9:._-]{1,64}$/;

export default async function execute(input, ctx) {
  const userId = String(input.userId ?? "");
  const name = String(input.name ?? "").trim();
  const scopes = input.scopes ?? [];
  const days = input.expiresInDays;
  if (!userId || !name || name.length > 100) fail("invalid_input", "userId and a name (at most 100 characters) are required.");
  if (!Array.isArray(scopes) || scopes.length > 50 || !scopes.every((s) => typeof s === "string" && SCOPE.test(s))) {
    fail("invalid_input", "scopes are up to 50 names of letters, digits and : . _ -");
  }
  if (days != null && (!Number.isInteger(days) || days < 1 || days > 3650)) fail("invalid_input", "expiresInDays 1-3650.");
  if (!(await userById(ctx, userId))) fail("unknown_user", "No such user.");
  const now = nowSeconds(ctx);
  if (await claimedJustNow(ctx, userId, now)) fail("invalid_input", CLAIMED_JUST_NOW);
  const prefix = `bk_${randomBytes(6).toString("hex")}`;
  const apiKey = `${prefix}_${randomBytes(32).toString("base64url")}`;
  const id = newId("key_");
  const expiresAt = days == null ? null : now + days * 86400;
  await ctx.sql(
    "INSERT INTO blok_auth_api_keys (id, user_id, name, prefix, key_hash, scopes, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, CAST($7 AS BIGINT), $8)",
    [id, userId, name, prefix, sha256(apiKey), JSON.stringify(scopes), expiresAt, now],
  );
  return { keyId: id, apiKey, prefix, name, scopes, expiresAt };
}
