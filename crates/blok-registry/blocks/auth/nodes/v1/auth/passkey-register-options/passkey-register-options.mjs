// Official @blok/auth passkey registration, step one (adapter: {{ADAPTER}}).
// Makes a single-use challenge (5 minutes, only its SHA-256 kept) bound to the signed-in user and
// answers the options for navigator.credentials.create(): ES256, EdDSA and RS256 keys, attestation
// "none", a discoverable credential, and the user's passkeys excluded so one device registers once.
import { randomBytes } from "node:crypto";
import { fail, nowSeconds, sha256, userById } from "../lib/lib.mjs";
import { ALGORITHMS, b64url } from "../lib/webauthn.mjs";

const CHALLENGE_TTL_SECONDS = 300;

export default async function execute(input, ctx) {
  const rpId = String(input.rpId ?? "").trim().toLowerCase();
  if (!/^[a-z0-9.-]{1,253}$/.test(rpId)) fail("not_configured", "Passkeys need BLOK_PUBLIC_WEBAUTHN_RP_ID (the site's domain).");
  const user = await userById(ctx, String(input.userId ?? ""));
  if (!user) fail("unknown_user", "No such user.");
  const now = nowSeconds(ctx);
  const challenge = b64url(randomBytes(32));
  await ctx.sql("DELETE FROM blok_auth_webauthn_challenges WHERE expires_at < $1", [now - 3600]);
  await ctx.sql(
    "INSERT INTO blok_auth_webauthn_challenges (challenge_hash, purpose, user_id, expires_at, created_at) VALUES ($1, 'register', $2, $3, $4)",
    [sha256(challenge), user.id, now + CHALLENGE_TTL_SECONDS, now],
  );
  const existing = (await ctx.sql("SELECT credential_id, transports FROM blok_auth_passkeys WHERE user_id = $1", [user.id])).rows;
  const rpName = String(input.rpName ?? "").trim() || rpId;
  return {
    options: {
      challenge,
      rp: { id: rpId, name: rpName },
      user: { id: b64url(Buffer.from(user.id)), name: user.email, displayName: user.email },
      pubKeyCredParams: ALGORITHMS.map((alg) => ({ type: "public-key", alg })),
      timeout: CHALLENGE_TTL_SECONDS * 1000,
      attestation: "none",
      authenticatorSelection: { residentKey: "required", requireResidentKey: true, userVerification: "preferred" },
      excludeCredentials: existing.map((row) => ({
        type: "public-key",
        id: row.credential_id,
        transports: row.transports ? String(row.transports).split(",") : [],
      })),
    },
    expiresAt: now + CHALLENGE_TTL_SECONDS,
  };
}
