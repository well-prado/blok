// Official @blok/auth passkey registration, step two (adapter: {{ADAPTER}}).
// Checks what navigator.credentials.create() answered: clientDataJSON (type webauthn.create, the
// configured origin, a challenge this user was given, unexpired and spent here once), the
// attestation object (CBOR; attestation "none": the statement is not trusted, only the key is
// kept), the authenticator data (rpIdHash of the configured rpId, user present, and the attested
// credential whose id is the one sent) and the COSE key (ES256, EdDSA or RS256 of 2048 bits or
// more). Stores the credential id, the COSE key and the sign count.
import { CLAIMED_JUST_NOW, claimedJustNow, fail, nowSeconds, sha256 } from "../lib/lib.mjs";
import {
  FLAG_BS, FLAG_UV, b64url, checkAuthenticator, checkClientData, coseToKey, decodeCborAll, fromB64url,
  parseAuthenticatorData, parseOrFail, relyingParty,
} from "../lib/webauthn.mjs";

function readAttestation(encoded) {
  const raw = fromB64url(encoded);
  if (!raw) fail("invalid_credential", "attestationObject is not base64url.");
  const object = parseOrFail(() => decodeCborAll(raw));
  if (!(object instanceof Map) || typeof object.get("fmt") !== "string" || !Buffer.isBuffer(object.get("authData"))) {
    fail("invalid_credential", "attestationObject has no fmt or authData.");
  }
  return parseOrFail(() => parseAuthenticatorData(object.get("authData")));
}

async function spendChallenge(ctx, challenge, userId, now) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_webauthn_challenges SET used_at = $1 WHERE challenge_hash = $2 AND purpose = 'register' AND user_id = $3 AND used_at IS NULL AND expires_at > $1",
    [now, sha256(challenge), userId],
  );
  if (rowsAffected !== 1) fail("invalid_challenge", "This passkey request expired or was already used; start again.");
}

export default async function execute(input, ctx) {
  const { rpId, origins } = relyingParty(input);
  const userId = String(input.userId ?? "");
  const credential = input.credential ?? {};
  const response = credential.response ?? {};
  if (credential.type !== "public-key" || typeof credential.id !== "string") fail("invalid_credential", "Not a public-key credential.");
  const clientData = checkClientData(response.clientDataJSON, "webauthn.create", origins);
  const now = nowSeconds(ctx);
  if (await claimedJustNow(ctx, userId, now)) fail("invalid_challenge", CLAIMED_JUST_NOW);
  await spendChallenge(ctx, clientData.challenge, userId, now);
  const auth = readAttestation(response.attestationObject);
  checkAuthenticator(auth, rpId, input.requireUserVerification === true);
  if (!auth.credential) fail("invalid_credential", "The authenticator data holds no credential.");
  const credentialId = b64url(auth.credential.id);
  const sentIds = [credential.id, credential.rawId].filter((id) => id != null).map((id) => b64url(fromB64url(String(id)) ?? Buffer.alloc(0)));
  if (sentIds.some((id) => id !== credentialId)) fail("invalid_credential", "The credential id is not the one the authenticator made.");
  const key = coseToKey(auth.credential.cose);
  if (!key) fail("unsupported_algorithm", "The passkey's key is not ES256, EdDSA or RS256 (2048 bits or more).");
  const transports = Array.isArray(response.transports)
    ? response.transports.filter((t) => typeof t === "string" && /^[a-z-]{1,20}$/.test(t)).slice(0, 8).join(",")
    : "";
  const name = String(input.name ?? "").trim().slice(0, 100) || "Passkey";
  const { rowsAffected } = await ctx.sql(
    "INSERT INTO blok_auth_passkeys (credential_id, user_id, public_key, algorithm, sign_count, transports, name, backed_up, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (credential_id) DO NOTHING",
    [credentialId, userId, b64url(auth.credential.publicKey), key.alg, auth.signCount, transports, name, auth.flags & FLAG_BS ? 1 : 0, now],
  );
  if (rowsAffected !== 1) fail("credential_exists", "This passkey is already registered.");
  return { credentialId, name, algorithm: key.alg, userVerified: (auth.flags & FLAG_UV) !== 0, createdAt: now };
}
