// Official @blok/auth TOTP enrollment (adapter: {{ADAPTER}}).
// Makes a new TOTP secret (RFC 6238) for a user and keeps it pending until auth/totp-challenge@1
// sees a first right code; from then on every sign-in of the user asks for a code. Enrolling
// again before that replaces the pending secret; a confirmed one answers `totp_already_enabled`.
// With the totp-key connection bound the secret is stored encrypted (AES-256-GCM).
import { fail, newTotpSecret, nowSeconds, sealTotpSecret, totpUri, userById } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const user = await userById(ctx, String(input.userId ?? ""));
  if (!user) fail("unknown_user", "No such user.");
  const issuer = String(input.issuer ?? "BLOK").trim() || "BLOK";
  const secret = newTotpSecret();
  const { rowsAffected } = await ctx.sql(
    "INSERT INTO blok_auth_totp (user_id, secret, created_at) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO UPDATE SET secret = excluded.secret, created_at = excluded.created_at, last_step = NULL WHERE blok_auth_totp.confirmed_at IS NULL",
    [user.id, sealTotpSecret(ctx, user.id, secret), nowSeconds(ctx)],
  );
  if (rowsAffected !== 1) fail("totp_already_enabled", "Two-factor sign-in is already on for this user.");
  return { secret, uri: totpUri(secret, user.email, issuer) };
}
