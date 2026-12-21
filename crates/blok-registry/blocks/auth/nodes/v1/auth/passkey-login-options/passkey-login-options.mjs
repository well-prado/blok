// Official @blok/auth passkey sign-in, step one (adapter: {{ADAPTER}}).
// Makes a single-use challenge (5 minutes, only its SHA-256 kept) and answers the options for
// navigator.credentials.get(). No e-mail is asked and no credential listed: the passkey is
// discoverable, so the answer never says whether an account exists.
import { randomBytes } from "node:crypto";
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import { b64url } from "../lib/webauthn.mjs";

const CHALLENGE_TTL_SECONDS = 300;

export default async function execute(input, ctx) {
  const rpId = String(input.rpId ?? "").trim().toLowerCase();
  if (!/^[a-z0-9.-]{1,253}$/.test(rpId)) fail("not_configured", "Passkeys need BLOK_PUBLIC_WEBAUTHN_RP_ID (the site's domain).");
  const now = nowSeconds(ctx);
  const challenge = b64url(randomBytes(32));
  await ctx.sql("DELETE FROM blok_auth_webauthn_challenges WHERE expires_at < $1", [now - 3600]);
  await ctx.sql(
    "INSERT INTO blok_auth_webauthn_challenges (challenge_hash, purpose, user_id, expires_at, created_at) VALUES ($1, 'login', NULL, $2, $3)",
    [sha256(challenge), now + CHALLENGE_TTL_SECONDS, now],
  );
  return {
    options: { challenge, rpId, timeout: CHALLENGE_TTL_SECONDS * 1000, userVerification: "preferred", allowCredentials: [] },
    expiresAt: now + CHALLENGE_TTL_SECONDS,
  };
}
