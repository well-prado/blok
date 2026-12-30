// @blok/auth provider mode (`--with provider`, module auth/lib@1): the app becomes an OpenID
// Connect provider for other apps (ADR 0054 of BLOK Cloud). Authorization code with PKCE S256
// only, single-use rotating refresh tokens, the device grant (RFC 8628), ES256 keys that rotate
// without signing anyone out. Rows live in the project database (migrations/blok_auth_3_4.sql).
//
// The `oauth` connection: issuer (this app's public URL, https://id.example), secret (32 bytes as
// 64 hex digits or base64: seals the private keys), devicePage (the page where a person types a
// device code, default /device), emailsVerified ("true" when every user's e-mail was checked, as
// in an invite-only app; else only passwordless users' e-mails count as verified).
import {
  createCipheriv, createDecipheriv, createHash, createPrivateKey, createPublicKey, generateKeyPairSync,
  randomBytes, randomUUID, sign, verify,
} from "node:crypto";
import { NO_PASSWORD, fail, newSecret, sameText, sha256, userById } from "./lib.mjs";

export const CODE_TTL_SECONDS = 60;
export const TOKEN_TTL_SECONDS = 15 * 60;
export const REFRESH_TTL_SECONDS = 30 * 24 * 60 * 60;
export const DEVICE_TTL_SECONDS = 10 * 60;
export const DEVICE_INTERVAL_SECONDS = 2;
// A `next` key sits in the JWKS this long before it signs: longer than any verifier's cache.
export const KEY_LEAD_SECONDS = 24 * 60 * 60;
// A retired key stays in the JWKS for the longest token it signed plus this margin.
export const KEY_RETIRE_MARGIN_SECONDS = 24 * 60 * 60;
export const ROTATION_DAYS = 90;
export const SCOPES = ["openid", "email", "profile", "offline_access"];
export const GRANTS = ["authorization_code", "refresh_token", "urn:ietf:params:oauth:grant-type:device_code"];
const REUSE_GRACE_SECONDS = 10;

function aesKey(text) {
  const t = String(text ?? "").trim();
  const tries = [/^[0-9a-fA-F]{64}$/.test(t) ? Buffer.from(t, "hex") : null, Buffer.from(t, "base64"), Buffer.from(t, "base64url")];
  return tries.find((b) => b && b.length === 32) ?? null;
}

/** The oauth connection, checked (`oauth_not_configured` when issuer or secret is missing or bad). */
export function oauthConfig(ctx) {
  const conn = ctx?.connections?.oauth ?? {};
  const issuer = String(conn.issuer ?? "").replace(/\/+$/, "");
  const sealKey = aesKey(conn.secret);
  if (!/^https?:\/\/[^/?#\s]+(\/[^?#\s]*)?$/.test(issuer) || !sealKey) {
    fail("oauth_not_configured", "The oauth connection needs issuer (this app's URL) and secret (32 bytes, 64 hex digits or base64): blokctl connection add oauth.");
  }
  const devicePage = String(conn.devicePage || "/device");
  return {
    issuer,
    sealKey,
    devicePage: devicePage.startsWith("/") ? devicePage : `/${devicePage}`,
    emailsVerified: conn.emailsVerified === true || conn.emailsVerified === "true",
  };
}

/** The scopes of a request this provider knows, in its order (unknown ones are dropped, RFC 6749 §3.3). */
export function knownScopes(text) {
  const asked = new Set(String(text ?? "").split(/\s+/).filter(Boolean));
  return SCOPES.filter((s) => asked.has(s));
}

const listOf = (text) => {
  try {
    const v = JSON.parse(String(text ?? "[]"));
    return Array.isArray(v) ? v.map(String) : [];
  } catch {
    return [];
  }
};

/** A client that is not revoked, its lists parsed; null when there is none. */
export async function clientById(ctx, clientId) {
  if (!clientId) return null;
  const row = (
    await ctx.sql(
      "SELECT client_id, name, secret_hash, auth_method, redirect_uris, post_logout_redirect_uris, grant_types, first_party FROM blok_oauth_clients WHERE client_id = $1 AND revoked_at IS NULL",
      [String(clientId)],
    )
  ).rows[0];
  if (!row) return null;
  return {
    ...row,
    redirect_uris: listOf(row.redirect_uris),
    post_logout_redirect_uris: listOf(row.post_logout_redirect_uris),
    grant_types: listOf(row.grant_types),
    first_party: Number(row.first_party) === 1,
  };
}

/** `Authorization: Basic` as (id, secret), form-decoded as RFC 6749 §2.3.1 says; null for any other header. */
function basicCredentials(header) {
  const m = /^Basic\s+([A-Za-z0-9+/=]+)\s*$/i.exec(String(header ?? ""));
  if (!m) return null;
  const text = Buffer.from(m[1], "base64").toString("utf8");
  const at = text.indexOf(":");
  if (at < 0) return null;
  const decode = (s) => {
    try {
      return decodeURIComponent(s.replace(/\+/g, " "));
    } catch {
      return s;
    }
  };
  return { id: decode(text.slice(0, at)), secret: decode(text.slice(at + 1)) };
}

/**
 * The client a token-endpoint request comes from: `client_secret_basic`, `client_secret_post`, or a
 * public client (`none`) naming itself by client_id. `invalid_client` for anything else.
 */
export async function authenticateClient(ctx, input) {
  const basic = basicCredentials(input.authorization);
  if (basic && input.clientId && input.clientId !== basic.id) fail("invalid_client", "Two different clients in one request.");
  const id = basic?.id ?? input.clientId;
  const secret = basic?.secret ?? input.clientSecret ?? null;
  const client = await clientById(ctx, id);
  if (!client) fail("invalid_client", "Unknown client.");
  if (client.auth_method === "none") {
    if (secret) fail("invalid_client", "This client is public: it has no secret.");
    return client;
  }
  if (!secret || !client.secret_hash || !sameText(sha256(String(secret)), client.secret_hash)) {
    fail("invalid_client", "Wrong client credentials.");
  }
  return client;
}

// ---- Keys: ES256 (P-256); the kid is the RFC 7638 thumbprint ----

function sealPrivate(cfg, kid, jwk) {
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", cfg.sealKey, nonce);
  cipher.setAAD(Buffer.from(`blok-oauth-key:${kid}`));
  const sealed = Buffer.concat([cipher.update(JSON.stringify(jwk), "utf8"), cipher.final(), cipher.getAuthTag()]);
  return `v1.${Buffer.concat([nonce, sealed]).toString("base64url")}`;
}

function openPrivate(cfg, kid, stored) {
  const raw = Buffer.from(String(stored).replace(/^v1\./, ""), "base64url");
  const decipher = createDecipheriv("aes-256-gcm", cfg.sealKey, raw.subarray(0, 12));
  decipher.setAAD(Buffer.from(`blok-oauth-key:${kid}`));
  decipher.setAuthTag(raw.subarray(raw.length - 16));
  try {
    const text = Buffer.concat([decipher.update(raw.subarray(12, raw.length - 16)), decipher.final()]).toString("utf8");
    return createPrivateKey({ key: JSON.parse(text), format: "jwk" });
  } catch {
    fail("oauth_not_configured", `The signing key ${kid} does not open with the oauth connection's secret: bind the secret it was sealed with.`);
  }
}

export function thumbprint(jwk) {
  const canonical = JSON.stringify({ crv: jwk.crv, kty: jwk.kty, x: jwk.x, y: jwk.y });
  return createHash("sha256").update(canonical).digest("base64url");
}

/** Writes a new key in `state` (next, or current when `activatedAt` is given); answers its kid. */
export async function createKey(ctx, cfg, state, now) {
  const { publicKey, privateKey } = generateKeyPairSync("ec", { namedCurve: "P-256" });
  const pub = publicKey.export({ format: "jwk" });
  const kid = thumbprint(pub);
  const jwk = { kty: pub.kty, crv: pub.crv, x: pub.x, y: pub.y, kid, alg: "ES256", use: "sig" };
  // CAST: Postgres types a null parameter as text. A unique index allows one current key: of two workers making the first, one row stays.
  await ctx.sql(
    "INSERT INTO blok_oauth_keys (kid, alg, public_jwk, private_sealed, state, created_at, activated_at) VALUES ($1, 'ES256', $2, $3, $4, $5, CAST($6 AS BIGINT)) ON CONFLICT DO NOTHING",
    [kid, JSON.stringify(jwk), sealPrivate(cfg, kid, privateKey.export({ format: "jwk" })), state, now, state === "current" ? now : null],
  );
  return kid;
}

/** The key that signs now; the first one is made on first use. */
export async function signingKey(ctx, cfg, now) {
  const pick = async () =>
    (await ctx.sql("SELECT kid, private_sealed FROM blok_oauth_keys WHERE state = 'current' ORDER BY activated_at DESC LIMIT 1", [])).rows[0];
  let row = await pick();
  if (!row) {
    await createKey(ctx, cfg, "current", now);
    row = await pick();
  }
  return { kid: row.kid, privateKey: openPrivate(cfg, row.kid, row.private_sealed) };
}

/** The public keys a verifier may meet: next, current, and retired ones still in their margin. */
export async function publishedKeys(ctx, now) {
  const { rows } = await ctx.sql(
    "SELECT kid, public_jwk, state FROM blok_oauth_keys WHERE state IN ('next', 'current') OR (state = 'retired' AND retire_after > $1) ORDER BY created_at DESC, kid",
    [now],
  );
  return rows.map((r) => ({ ...JSON.parse(r.public_jwk), kid: r.kid }));
}

const b64json = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");

export function signJwt(key, payload, typ = "JWT") {
  const input = `${b64json({ alg: "ES256", typ, kid: key.kid })}.${b64json(payload)}`;
  const sig = sign("sha256", Buffer.from(input), { key: key.privateKey, dsaEncoding: "ieee-p1363" });
  return `${input}.${sig.toString("base64url")}`;
}

/**
 * The claims of a token this provider signed (`typ` when given), or null: a published key's
 * signature, this issuer, and unless `allowExpired`, not expired.
 */
export async function verifyJwt(ctx, cfg, token, now, { typ = null, allowExpired = false } = {}) {
  const parts = String(token ?? "").split(".");
  if (parts.length !== 3) return null;
  let header;
  let claims;
  try {
    header = JSON.parse(Buffer.from(parts[0], "base64url").toString("utf8"));
    claims = JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8"));
  } catch {
    return null;
  }
  if (header?.alg !== "ES256" || (typ && header.typ !== typ) || typeof header.kid !== "string") return null;
  const jwk = (await publishedKeys(ctx, now)).find((k) => k.kid === header.kid);
  if (!jwk) return null;
  const ok = verify(
    "sha256",
    Buffer.from(`${parts[0]}.${parts[1]}`),
    { key: createPublicKey({ key: jwk, format: "jwk" }), dsaEncoding: "ieee-p1363" },
    Buffer.from(parts[2], "base64url"),
  );
  if (!ok || claims?.iss !== cfg.issuer || typeof claims.sub !== "string") return null;
  if (!allowExpired && !(Number(claims.exp) > now)) return null;
  return claims;
}

// ---- Tokens ----

/** The left half of SHA-256 of the access token (OIDC Core §3.1.3.6 at_hash). */
const atHash = (token) => createHash("sha256").update(token).digest().subarray(0, 16).toString("base64url");

function emailClaims(cfg, user) {
  return { email: user.email, email_verified: cfg.emailsVerified || user.password_hash === NO_PASSWORD };
}

/**
 * The token response for `user` and `client`: an ES256 access token (RFC 9068), an id_token when
 * `openid` was granted, and a refresh token (a new family, or `familyId` on a refresh) when the
 * client may refresh.
 */
export async function issueTokens(ctx, cfg, grant, now) {
  const { client, user, scopes, nonce = null, authTime, familyId = null, sessionEndsAt = null, codeHash = null, spent = null } = grant;
  const key = await signingKey(ctx, cfg, now);
  const scope = scopes.join(" ");
  const accessToken = signJwt(
    key,
    { iss: cfg.issuer, sub: user.id, aud: client.client_id, client_id: client.client_id, scope, iat: now, exp: now + TOKEN_TTL_SECONDS, jti: randomUUID() },
    "at+jwt",
  );
  const out = { access_token: accessToken, token_type: "Bearer", expires_in: TOKEN_TTL_SECONDS, scope };
  if (scopes.includes("openid")) {
    const claims = {
      iss: cfg.issuer, sub: user.id, aud: client.client_id, azp: client.client_id, iat: now, exp: now + TOKEN_TTL_SECONDS,
      auth_time: authTime, at_hash: atHash(accessToken),
    };
    if (nonce) claims.nonce = nonce;
    if (scopes.includes("email")) Object.assign(claims, emailClaims(cfg, user));
    out.id_token = signJwt(key, claims);
  }
  if (client.grant_types.includes("refresh_token")) {
    const refreshToken = newSecret("ort_");
    if (spent) await rotateRefresh(ctx, spent, sha256(refreshToken), scope, now);
    else await ctx.sql(
      "INSERT INTO blok_oauth_refresh_tokens (token_hash, family_id, client_id, user_id, scope, auth_time, code_hash, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
      [sha256(refreshToken), familyId ?? randomUUID(), client.client_id, user.id, scope, authTime, codeHash, sessionEndsAt ?? now + REFRESH_TTL_SECONDS, now],
    );
    out.refresh_token = refreshToken;
  }
  return out;
}

/**
 * Gives the row of the token `spendRefresh` spent the hash of the next one, and keeps the spent hash
 * in a row of its own. The live token never changes rows, so whatever ends the family at that moment
 * waits for the row and ends the new token (as auth/refresh@1 does for the app's own sessions).
 */
async function rotateRefresh(ctx, spent, hash, scope, now) {
  try {
    await ctx.sql([
      {
        sql: "UPDATE blok_oauth_refresh_tokens SET token_hash = $1, scope = $2, created_at = $3, used_at = NULL WHERE token_hash = $4 AND revoked_at IS NULL",
        params: [hash, scope, now, spent.token_hash],
        expect: { rows: 1 },
      },
      {
        sql: "INSERT INTO blok_oauth_refresh_tokens (token_hash, family_id, client_id, user_id, scope, auth_time, expires_at, used_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        params: [
          spent.token_hash, spent.family_id, spent.client_id, spent.user_id, spent.scope, Number(spent.auth_time), Number(spent.expires_at),
          Number(spent.used_at), Number(spent.created_at),
        ],
      },
    ]);
  } catch (err) {
    if (err?.code !== "sql_expect_failed") throw err;
    fail("invalid_grant", "The session ended: sign in again.");
  }
}

/**
 * Spends a client's refresh token once and answers its row; a spent one replayed ends its family. A
 * family with a token already ended is over, also when an older release left another of its tokens live.
 */
export async function spendRefresh(ctx, client, presented, now) {
  const hash = sha256(String(presented ?? ""));
  const { rowsAffected } = await ctx.sql(
    `UPDATE blok_oauth_refresh_tokens SET used_at = $1 WHERE token_hash = $2 AND client_id = $3 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > $1
      AND NOT EXISTS (SELECT 1 FROM blok_oauth_refresh_tokens ended WHERE ended.family_id = blok_oauth_refresh_tokens.family_id AND ended.revoked_at IS NOT NULL)`,
    [now, hash, client.client_id],
  );
  const row = (
    await ctx.sql(
      "SELECT token_hash, family_id, client_id, user_id, scope, auth_time, expires_at, used_at, created_at FROM blok_oauth_refresh_tokens WHERE token_hash = $1",
      [hash],
    )
  ).rows[0];
  if (rowsAffected !== 1) {
    if (row && row.client_id === client.client_id && row.used_at != null && now - Number(row.used_at) > REUSE_GRACE_SECONDS) {
      await revokeFamily(ctx, row.family_id, now);
    }
    fail("invalid_grant", "The refresh token is unknown, spent, revoked or expired: sign in again.");
  }
  return row;
}

export async function revokeFamily(ctx, familyId, now) {
  await ctx.sql("UPDATE blok_oauth_refresh_tokens SET revoked_at = $1 WHERE family_id = $2 AND revoked_at IS NULL", [now, familyId]);
}

/** The user behind a grant, or `invalid_grant` when it is gone. */
export async function grantUser(ctx, userId) {
  const user = await userById(ctx, userId);
  if (!user) fail("invalid_grant", "The user of this grant no longer exists.");
  return user;
}

export const pkceS256 = (verifier) => createHash("sha256").update(String(verifier)).digest("base64url");
export const isPkceText = (text) => /^[A-Za-z0-9._~-]{43,128}$/.test(String(text ?? ""));
export const newCode = () => newSecret("ac_");
export const newDeviceCode = () => newSecret("dc_");

// Device user codes: eight letters without vowels (no words, no 0/O 1/I), shown as XXXX-XXXX.
const USER_CODE_LETTERS = "BCDFGHJKLMNPQRSTVWXZ";
export function newUserCode() {
  const bytes = randomBytes(8);
  const text = [...bytes].map((b) => USER_CODE_LETTERS[b % USER_CODE_LETTERS.length]).join("");
  return `${text.slice(0, 4)}-${text.slice(4)}`;
}
export function normalizeUserCode(value) {
  const text = String(value ?? "").toUpperCase().replace(/[^A-Z]/g, "");
  return text.length === 8 ? `${text.slice(0, 4)}-${text.slice(4)}` : null;
}
