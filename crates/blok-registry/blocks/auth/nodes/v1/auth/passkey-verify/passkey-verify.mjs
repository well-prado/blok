// Official @blok/auth passkey sign-in, step two (adapter: {{ADAPTER}}).
// Checks what navigator.credentials.get() answered: clientDataJSON (type webauthn.get, the
// configured origin, a sign-in challenge unexpired and spent here once), the credential (one this
// app registered), the authenticator data (rpIdHash of the configured rpId, user present) and the
// signature over authenticatorData || SHA-256(clientDataJSON) with the stored COSE key. The sign
// count must grow (unless the authenticator keeps none: both 0); a count that does not is a cloned
// authenticator and is refused. Answers the user: follow it with auth/mfa-pending@1 (a user with
// TOTP on) and auth/issue-session@1.
import { fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import {
  FLAG_UV, b64url, checkAuthenticator, checkClientData, fromB64url, parseAuthenticatorData, parseOrFail, relyingParty,
  sha256Bytes, verifyCose,
} from "../lib/webauthn.mjs";

async function spendChallenge(ctx, challenge, now) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_webauthn_challenges SET used_at = $1 WHERE challenge_hash = $2 AND purpose = 'login' AND used_at IS NULL AND expires_at > $1",
    [now, sha256(challenge)],
  );
  if (rowsAffected !== 1) fail("invalid_challenge", "This sign-in request expired or was already used; start again.");
}

function bytesOf(value, what) {
  const bytes = fromB64url(value);
  if (!bytes) fail("invalid_credential", `${what} is not base64url.`);
  return bytes;
}

async function recordCount(ctx, row, signCount, now) {
  const stored = Number(row.sign_count);
  if ((signCount > 0 || stored > 0) && signCount <= stored) {
    fail("possible_clone", "This passkey's counter went back: it may have been copied. Sign in another way.");
  }
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_passkeys SET sign_count = $1, last_used_at = $2 WHERE credential_id = $3 AND sign_count = $4",
    [signCount, now, row.credential_id, stored],
  );
  if (rowsAffected !== 1) fail("possible_clone", "This passkey was used at the same moment elsewhere.");
}

export default async function execute(input, ctx) {
  const { rpId, origins } = relyingParty(input);
  const credential = input.credential ?? {};
  const response = credential.response ?? {};
  if (credential.type !== "public-key" || typeof credential.id !== "string") fail("invalid_credential", "Not a public-key credential.");
  const clientData = checkClientData(response.clientDataJSON, "webauthn.get", origins);
  const authData = bytesOf(response.authenticatorData, "authenticatorData");
  const signature = bytesOf(response.signature, "signature");
  const now = nowSeconds(ctx);
  await spendChallenge(ctx, clientData.challenge, now);
  const credentialId = b64url(bytesOf(credential.id, "id"));
  const row = (
    await ctx.sql("SELECT credential_id, user_id, public_key, sign_count FROM blok_auth_passkeys WHERE credential_id = $1", [credentialId])
  ).rows[0];
  if (!row) fail("unknown_credential", "This passkey is not registered here.");
  const auth = parseOrFail(() => parseAuthenticatorData(authData));
  checkAuthenticator(auth, rpId, input.requireUserVerification === true);
  const signed = Buffer.concat([authData, sha256Bytes(clientData.raw)]);
  if (!verifyCose(fromB64url(row.public_key), signed, signature)) fail("invalid_credential", "The passkey's signature does not verify.");
  const handle = response.userHandle == null || response.userHandle === "" ? null : fromB64url(response.userHandle);
  if (handle && handle.toString("utf8") !== row.user_id) fail("invalid_credential", "The passkey answered for another user.");
  await recordCount(ctx, row, auth.signCount, now);
  return { userId: row.user_id, credentialId, signCount: auth.signCount, userVerified: (auth.flags & FLAG_UV) !== 0 };
}
