// @blok/auth shared code (module auth/lib@1): the one session format every sign-in path uses
// (password, code, magic link, API-key owners, and later OAuth and passkeys), plus TOTP.
// Rows live in the project database (`ctx.sql`); the tables come from migrations/blok_auth*.sql.
import { createCipheriv, createDecipheriv, createHash, createHmac, randomBytes, randomUUID, scryptSync, timingSafeEqual } from "node:crypto";
import { UNSCOPED, scopeOf, tenantClaim } from "./tenancy.mjs";

export { TENANT_COLUMN, scopeOf, tenantOf } from "./tenancy.mjs";

// The access token expires soon; the refresh token renews it until the session ends (ADR 0030).
export const ACCESS_TTL_SECONDS = 15 * 60;
export const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60;
// The password hash of a user made without a password: no password ever verifies against it.
export const NO_PASSWORD = "!";

export const sha256 = (text) => createHash("sha256").update(text).digest("hex");
// `ctx.now` is the host clock in unix ms, fixed by a test file's `now` (older hosts send none).
export const nowSeconds = (ctx) => Math.floor((ctx?.now ?? Date.now()) / 1000);
export const newId = (prefix) => `${prefix}${randomUUID().replace(/-/g, "").slice(0, 16)}`;
export const newSecret = (prefix) => `${prefix}${randomBytes(32).toString("base64url")}`;

export function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  throw err;
}

/** Compares two strings in constant time (for hashes of equal length). */
export function sameText(a, b) {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && timingSafeEqual(x, y);
}

/** A lower-cased e-mail, or null when it is not one. */
export function normalizeEmail(value) {
  const email = String(value ?? "").trim().toLowerCase();
  const at = email.indexOf("@");
  return at > 0 && at < email.length - 1 && !/\s/.test(email) && email.length <= 254 ? email : null;
}

// The `kid` names the secret, so `blokctl serve` keeps accepting this token after BLOK_JWT_SECRET
// rotates (the old secret moves to BLOK_JWT_PREVIOUS_SECRETS).
function signHs256Jwt(secret, payload) {
  const kid = createHmac("sha256", secret).update("blok-kid").digest("hex").slice(0, 16);
  const h = Buffer.from(JSON.stringify({ alg: "HS256", typ: "JWT", kid })).toString("base64url");
  const b = Buffer.from(JSON.stringify(payload)).toString("base64url");
  const sig = createHmac("sha256", secret).update(`${h}.${b}`).digest("base64url");
  return `${h}.${b}.${sig}`;
}

// `dev:` tokens are accepted only by `blokctl dev`; `blokctl serve` rejects them. `sid` is the session
// (`familyId`): a workflow reads it as `${auth.claims.sid}`, and claimedJustNow asks if it still lives.
export function accessToken(ctx, user, now, familyId) {
  const jwt = ctx?.connections?.jwt;
  if (!jwt?.secret) return `dev:${user.id}`;
  const claims = { sub: user.id, sid: familyId, email: user.email, iat: now, exp: now + ACCESS_TTL_SECONDS, ...tenantClaim(user) };
  if (jwt.issuer) claims.iss = jwt.issuer;
  if (jwt.audience) claims.aud = jwt.audience;
  return signHs256Jwt(jwt.secret, claims);
}

/**
 * Writes one refresh token of a session (`familyId`) and answers the session: a 15-minute access
 * token and a single-use refresh token, of which only the SHA-256 is stored. A new sign-in passes
 * a new family and `now + SESSION_TTL_SECONDS`. auth/refresh@1 renews the row this writes.
 */
export async function openSession(ctx, user, familyId, sessionEndsAt, now) {
  const refreshToken = newSecret("rt_");
  await ctx.sql(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES ($1, $2, $3, $4, $5)",
    [sha256(refreshToken), familyId, user.id, sessionEndsAt, now],
  );
  return { userId: user.id, token: accessToken(ctx, user, now, familyId), expiresIn: ACCESS_TTL_SECONDS, refreshToken };
}

/** A new session (a new family, 30 days) for a user already verified. */
export function signIn(ctx, user, now) {
  return openSession(ctx, user, randomUUID(), now + SESSION_TTL_SECONDS, now);
}

// `scope` (scopeOf of the step's input) is the tenant of an app that has tenants, else nothing.
export async function userById(ctx, id, scope = UNSCOPED) {
  return (
    await ctx.sql(`SELECT id, email, password_hash${scope.column} FROM blok_auth_users WHERE id = $1${scope.and(2)}`, [id, ...scope.params])
  ).rows[0];
}

export async function userByEmail(ctx, email, scope) {
  return (
    await ctx.sql(`SELECT id, email, password_hash${scope.column} FROM blok_auth_users WHERE email = $1${scope.and(2)}`, [email, ...scope.params])
  ).rows[0];
}

/**
 * Makes the user of `email` with `passwordHash` unless one exists; answers the row and whether it
 * is new. Another replica may make the same e-mail at the same moment: both read the one row back.
 * A password proves nothing about the e-mail, so that user is noted for claimEmail.
 */
export async function createUser(ctx, email, passwordHash, adapter, scope) {
  const id = newId("usr_");
  const { rowsAffected } = await ctx.sql(
    `INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at${scope.column}) VALUES ($1, $2, $3, $4, $5${scope.value(6)}) ON CONFLICT (${scope.unique("email")}) DO NOTHING`,
    [id, email, passwordHash, adapter, new Date().toISOString(), ...scope.params],
  );
  const created = rowsAffected === 1;
  if (created && passwordHash !== NO_PASSWORD) {
    await ctx.sql("INSERT INTO blok_auth_unproven_emails (user_id, created_at) VALUES ($1, $2)", [id, nowSeconds(ctx)]);
  }
  return { user: await userByEmail(ctx, email, scope), created };
}

// ---- The first proof of an e-mail. Whoever signed up with a password may have typed the e-mail
// of somebody else and waited: when its owner comes in by a code, a link or a provider, what was
// opened before that moment stops working. ----

const CLAIM_ENDS = [
  "UPDATE blok_auth_refresh_tokens SET revoked_at = $2 WHERE user_id = $1 AND revoked_at IS NULL",
  "UPDATE blok_auth_api_keys SET revoked_at = $2 WHERE user_id = $1 AND revoked_at IS NULL",
  "UPDATE blok_oauth_refresh_tokens SET revoked_at = $2 WHERE user_id = $1 AND revoked_at IS NULL",
];
const CLAIM_DROPS = [
  "DELETE FROM blok_auth_passkeys WHERE user_id = $1",
  "DELETE FROM blok_auth_webauthn_challenges WHERE user_id = $1",
  "DELETE FROM blok_auth_mfa_pending WHERE user_id = $1",
  "DELETE FROM blok_auth_totp WHERE user_id = $1 AND confirmed_at IS NULL",
  "DELETE FROM blok_oauth_codes WHERE user_id = $1",
  "DELETE FROM blok_oauth_devices WHERE user_id = $1",
];

/**
 * Whether nobody proved the e-mail of a password sign-up yet. Holds that answer until the step ends:
 * claimEmail waits for what the step adds to the account, or the step sees that it was claimed.
 */
async function stillUnproven(ctx, userId) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_unproven_emails SET created_at = created_at WHERE user_id = $1 AND claimed_at IS NULL",
    [userId],
  );
  return rowsAffected === 1;
}

/**
 * The person signing in just proved `user`'s e-mail. For a user who signed up with a password and
 * never proved it, the password, sessions, API keys and passkeys from before end here, once. With
 * a confirmed TOTP nothing changes: that second factor is asked of whoever comes in.
 */
export async function claimEmail(ctx, user, now) {
  if (!(await stillUnproven(ctx, user.id)) || (await confirmedTotp(ctx, user.id))) return;
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_unproven_emails SET claimed_at = $1 WHERE user_id = $2 AND claimed_at IS NULL",
    [now, user.id],
  );
  if (rowsAffected !== 1) return;
  // The password and the codes go first: a sign-in that is using one is waited for there, and the
  // session it opened is among those that end after.
  await ctx.sql([
    { sql: "UPDATE blok_auth_users SET password_hash = $2 WHERE id = $1", params: [user.id, NO_PASSWORD] },
    ...CLAIM_DROPS.map((sql) => ({ sql, params: [user.id] })),
    ...CLAIM_ENDS.map((sql) => ({ sql, params: [user.id, now] })),
  ]);
}

// How long after its `exp` a server may still take an access token (BLOK_JWT_LEEWAY_SECONDS, at most).
const MAX_LEEWAY_SECONDS = 300;

/**
 * Whether the account was claimed so recently that an access token from before it may still work, and
 * nothing says this caller's is a newer one. Until those end, nothing that outlives them (an API key, a
 * passkey, a second factor, a client's code) is given. `sessionId` is the caller's `${auth.claims.sid}`:
 * claimEmail ended every session from before, so one that still lives is the owner's.
 */
export async function claimedJustNow(ctx, userId, now, sessionId = null) {
  if (await stillUnproven(ctx, userId)) return false;
  const { rows } = await ctx.sql(
    "SELECT claimed_at FROM blok_auth_unproven_emails WHERE user_id = $1 AND claimed_at > $2",
    [userId, now - ACCESS_TTL_SECONDS - MAX_LEEWAY_SECONDS],
  );
  if (rows.length === 0) return false;
  if (typeof sessionId !== "string" || !sessionId) return true;
  const live = await ctx.sql(
    "SELECT family_id FROM blok_auth_refresh_tokens WHERE family_id = $1 AND user_id = $2 AND used_at IS NULL AND revoked_at IS NULL",
    [sessionId, userId],
  );
  return live.rows.length === 0;
}

export const CLAIMED_JUST_NOW = "This account was just confirmed by e-mail; for its safety, try again in 20 minutes.";

/**
 * Holds the passkey a sign-in was checked with until this step ends: whoever deletes it (claimEmail, the
 * person) waits, and then finds the session opened here among those to end. One already gone opens none.
 */
export async function holdPasskey(ctx, userId, credentialId) {
  await stillUnproven(ctx, userId); // First, as in claimEmail: two sign-ins never wait for each other.
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_passkeys SET last_used_at = last_used_at WHERE credential_id = $1 AND user_id = $2",
    [String(credentialId), userId],
  );
  if (rowsAffected !== 1) fail("unknown_user", "This passkey was removed; sign in another way.");
}

/** A path of this site (`/app?x=1`), never another origin (`//evil`, `https:`) or one a browser reads as such. */
export function isLocalPath(path) {
  return path.startsWith("/") && !/^\/[/\\]/.test(path) && !/[\u0000-\u001f\u007f]/.test(path);
}

// ---- Passwords (auth/verify-credentials@1 and @2): salted scrypt, compared in constant time ----

function hashPassword(password) {
  const salt = randomBytes(16).toString("hex");
  return `scrypt$${salt}$${scryptSync(password, salt, 32).toString("hex")}`;
}

// An unknown e-mail or a passwordless user (password_hash "!") has no scrypt hash: nothing
// verifies against it, and the refusal costs the same scrypt work as a wrong password.
function verifyPassword(password, stored) {
  const parts = String(stored ?? "").split("$");
  if (parts.length !== 3 || parts[0] !== "scrypt") {
    scryptSync(password, "blok-no-password", 32);
    return false;
  }
  const expected = Buffer.from(parts[2], "hex");
  const actual = scryptSync(password, parts[1], 32);
  return expected.length === actual.length && timingSafeEqual(expected, actual);
}

/**
 * The user `input.email` and `input.password` name, or `invalid_credentials`. An unknown e-mail
 * becomes a new user only when `input.allowSignup` is true.
 */
export async function checkCredentials(ctx, input, adapter) {
  const scope = scopeOf(input);
  const email = normalizeEmail(input.email);
  const password = String(input.password || "");
  if (!email || password.length < 8) {
    fail("invalid_credentials", "Valid email and password (min 8 chars) required.");
  }
  let row = await userByEmail(ctx, email, scope);
  let created = false;
  if (!row && input.allowSignup === true) {
    ({ user: row, created } = await createUser(ctx, email, hashPassword(password), adapter, scope));
  }
  if (!created && !verifyPassword(password, row?.password_hash)) {
    fail("invalid_credentials", "Invalid email or password.");
  }
  // The password is still that one, and stays so until this step ends: whoever changes it waits, and
  // then finds the session opened here among those to end.
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_users SET password_hash = password_hash WHERE id = $1 AND password_hash = $2",
    [row.id, row.password_hash],
  );
  if (rowsAffected !== 1) fail("invalid_credentials", "Invalid email or password.");
  return row;
}

// ---- TOTP (RFC 6238: SHA-1, 6 digits, 30-second steps, as authenticator apps expect) ----

const BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const TOTP_PERIOD = 30;

export function newTotpSecret() {
  const bytes = randomBytes(20);
  let bits = "";
  for (const byte of bytes) bits += byte.toString(2).padStart(8, "0");
  let out = "";
  for (let i = 0; i + 5 <= bits.length; i += 5) out += BASE32[parseInt(bits.slice(i, i + 5), 2)];
  return out;
}

function base32Bytes(secret) {
  let bits = "";
  for (const ch of String(secret).replace(/=+$/, "").toUpperCase()) {
    const v = BASE32.indexOf(ch);
    if (v < 0) return null;
    bits += v.toString(2).padStart(5, "0");
  }
  const out = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) out.push(parseInt(bits.slice(i, i + 8), 2));
  return Buffer.from(out);
}

export function totpAt(secret, step) {
  const key = base32Bytes(secret);
  if (!key) return null;
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(step));
  const mac = createHmac("sha1", key).update(counter).digest();
  const offset = mac[mac.length - 1] & 0x0f;
  const n = (mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000;
  return String(n).padStart(6, "0");
}

/** The time step `code` matches now (one step of drift each way), or null. Every candidate is compared. */
export function matchTotp(secret, code, now) {
  const typed = String(code ?? "");
  if (!/^[0-9]{6}$/.test(typed)) return null;
  const current = Math.floor(now / TOTP_PERIOD);
  let matched = null;
  for (const step of [current - 1, current, current + 1]) {
    if (sameText(totpAt(secret, step) ?? "", typed)) matched = step;
  }
  return matched;
}

export function totpUri(secret, account, issuer) {
  const label = encodeURIComponent(`${issuer}:${account}`);
  return `otpauth://totp/${label}?secret=${secret}&issuer=${encodeURIComponent(issuer)}&algorithm=SHA1&digits=6&period=${TOTP_PERIOD}`;
}

// ---- TOTP secret at rest: crypto/encrypt@1's format, `<kid>.<base64url(nonce ‖ ciphertext ‖ tag)>`
// (AES-256-GCM, aad `blok-auth-totp:<userId>`), under the optional totp-key connection (secret:
// 32 bytes as 64 hex digits or base64, kid, previous: `kid:key` pairs). Without it secrets are
// kept as typed; a base32 secret has no `.`, so both kinds read back. ----

function aesKey(text) {
  const t = String(text ?? "").trim();
  const tries = [/^[0-9a-fA-F]{64}$/.test(t) ? Buffer.from(t, "hex") : null, Buffer.from(t, "base64"), Buffer.from(t, "base64url")];
  const key = tries.find((b) => b && b.length === 32);
  if (!key) throw new Error("The totp-key connection's keys must be 32 bytes: 64 hex digits or base64.");
  return key;
}

function totpKeys(ctx) {
  const conn = ctx?.connections?.["totp-key"];
  if (!conn?.secret) return null;
  const kid = String(conn.kid || "k1");
  const keys = new Map([[kid, aesKey(conn.secret)]]);
  for (const pair of String(conn.previous ?? "").split(/[\s,]+/).filter(Boolean)) {
    const at = pair.indexOf(":");
    if (at > 0) keys.set(pair.slice(0, at), aesKey(pair.slice(at + 1)));
  }
  return { kid, keys };
}

const totpAad = (userId) => Buffer.from(`blok-auth-totp:${userId}`);

/** The TOTP secret as stored: encrypted under the totp-key connection when it is bound. */
export function sealTotpSecret(ctx, userId, secret) {
  const k = totpKeys(ctx);
  if (!k) return secret;
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", k.keys.get(k.kid), nonce);
  cipher.setAAD(totpAad(userId));
  const sealed = Buffer.concat([cipher.update(secret, "utf8"), cipher.final(), cipher.getAuthTag()]);
  return `${k.kid}.${Buffer.concat([nonce, sealed]).toString("base64url")}`;
}

/** The base32 TOTP secret of a stored value (plain, or sealed by sealTotpSecret). */
export function openTotpSecret(ctx, userId, stored) {
  const text = String(stored ?? "");
  const dot = text.indexOf(".");
  if (dot < 0) return text;
  const kid = text.slice(0, dot);
  const key = totpKeys(ctx)?.keys.get(kid);
  if (!key) throw new Error(`A TOTP secret is encrypted with key "${kid}": bind the totp-key connection with that key (kid or previous).`);
  const raw = Buffer.from(text.slice(dot + 1), "base64url");
  const decipher = createDecipheriv("aes-256-gcm", key, raw.subarray(0, 12));
  decipher.setAAD(totpAad(userId));
  decipher.setAuthTag(raw.subarray(raw.length - 16));
  return Buffer.concat([decipher.update(raw.subarray(12, raw.length - 16)), decipher.final()]).toString("utf8");
}

/**
 * Spends a TOTP code of `row.user_id`: the step must be newer than the last one used (a code
 * works once), checked and recorded in one statement so two requests cannot both use it. A secret
 * still kept plain is sealed on the way when the totp-key connection is bound.
 */
export async function spendTotp(ctx, row, code, now) {
  const secret = openTotpSecret(ctx, row.user_id, row.secret);
  const step = matchTotp(secret, code, now);
  if (step === null) return false;
  const stored = String(row.secret).includes(".") ? row.secret : sealTotpSecret(ctx, row.user_id, secret);
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_totp SET last_step = $1, confirmed_at = COALESCE(confirmed_at, $2), secret = $4 WHERE user_id = $3 AND (last_step IS NULL OR last_step < $1)",
    [step, now, row.user_id, stored],
  );
  return rowsAffected === 1;
}

// ---- Recovery codes: ten single-use codes (`xxxxx-xxxxx`, base32) a user with TOTP on types in
// place of an authenticator code; only SHA-256(userId:code) is kept. ----

export const RECOVERY_CODES = 10;
const recoveryText = (code) => String(code ?? "").toLowerCase().replace(/[\s-]/g, "");
const isRecoveryCode = (code) => /^[a-z2-7]{10}$/.test(recoveryText(code));
const recoveryHash = (userId, code) => sha256(`${userId}:${recoveryText(code)}`);

/** Replaces the user's recovery codes with ten new ones, in one transaction; answers them. */
export async function replaceRecoveryCodes(ctx, userId, now) {
  const codes = Array.from({ length: RECOVERY_CODES }, () => {
    const text = newTotpSecret().toLowerCase().slice(0, 10);
    return `${text.slice(0, 5)}-${text.slice(5)}`;
  });
  await ctx.sql([
    { sql: "DELETE FROM blok_auth_recovery_codes WHERE user_id = $1", params: [userId] },
    ...codes.map((code) => ({
      sql: "INSERT INTO blok_auth_recovery_codes (user_id, code_hash, created_at) VALUES ($1, $2, $3)",
      params: [userId, recoveryHash(userId, code), now],
    })),
  ]);
  return codes;
}

async function spendRecoveryCode(ctx, userId, code, now) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_recovery_codes SET used_at = $1 WHERE user_id = $2 AND code_hash = $3 AND used_at IS NULL",
    [now, userId, recoveryHash(userId, code)],
  );
  return rowsAffected === 1;
}

/** The user's confirmed TOTP row, or none. */
export async function confirmedTotp(ctx, userId) {
  return (
    await ctx.sql("SELECT user_id, secret FROM blok_auth_totp WHERE user_id = $1 AND confirmed_at IS NOT NULL", [userId])
  ).rows[0];
}

/** Spends a second factor of a confirmed TOTP row: a 6-digit code, or else a recovery code. */
export async function spendSecondFactor(ctx, row, code, now) {
  if (isRecoveryCode(code)) return spendRecoveryCode(ctx, row.user_id, code, now);
  return spendTotp(ctx, row, code, now);
}

/**
 * The second factor at sign-in: a user with a confirmed TOTP must give a valid, unused code or
 * recovery code (`totp_required` without one, `invalid_totp` for a wrong or reused one). Others pass.
 */
export async function requireSecondFactor(ctx, userId, code, now) {
  const row = await confirmedTotp(ctx, userId);
  if (!row) return;
  if (code == null || code === "") fail("totp_required", "Enter the code from your authenticator app.");
  if (!(await spendSecondFactor(ctx, row, code, now))) fail("invalid_totp", "The authenticator code is wrong or was already used.");
}

// ---- A sign-in held for the second factor (auth/mfa-pending@1, auth/mfa-verify@1): the first
// factor passed with no second one beside it (an OpenID Connect callback, a passkey, a sign-in
// code or magic link), so the block keeps SHA-256 of a random token bound to the user for five minutes;
// each try spends one of five attempts first, and the session opens once. ----

export const PENDING_TTL_SECONDS = 5 * 60;
const PENDING_MAX_ATTEMPTS = 5;

/** A new pending token for `userId` (shown once; only its hash is kept). */
export async function openPending(ctx, userId, now) {
  const token = newSecret("mfa_");
  await ctx.sql(
    "INSERT INTO blok_auth_mfa_pending (token_hash, user_id, attempts, expires_at, created_at) VALUES ($1, $2, 0, $3, $4)",
    [sha256(token), userId, now + PENDING_TTL_SECONDS, now],
  );
  return token;
}

/** The user of a live pending token, after spending one of its tries (`invalid_pending` else). */
export async function tryPending(ctx, token, now) {
  const hash = sha256(String(token ?? ""));
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_mfa_pending SET attempts = attempts + 1 WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2 AND attempts < $3",
    [hash, now, PENDING_MAX_ATTEMPTS],
  );
  if (rowsAffected !== 1) fail("invalid_pending", "This sign-in expired, was finished or had too many tries; sign in again.");
  return (await ctx.sql("SELECT user_id FROM blok_auth_mfa_pending WHERE token_hash = $1", [hash])).rows[0].user_id;
}

/** Spends a pending token once (a guarded update: of two parallel finishes, one wins). */
export async function spendPending(ctx, token, now) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_mfa_pending SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL",
    [now, sha256(String(token ?? ""))],
  );
  if (rowsAffected !== 1) fail("invalid_pending", "This sign-in was already finished; sign in again.");
}

// ---- OpenID Connect (auth/oidc-start@1, auth/oidc-exchange@1): the provider's settings come
// from the step's `oidc` connection (issuer, clientId, clientSecret?, redirectUri, scopes?); its
// endpoints from discovery, kept for ten minutes per worker, or from the connection itself
// (authorizationEndpoint, tokenEndpoint, jwksUri) for a provider that publishes no discovery.
// Other providers live in the same connection under a name: `google.issuer`, `google.clientId`,
// ... (provider "google"); the plain fields are the default provider, `oidc`. ----

const DISCOVERY_TTL_MS = 10 * 60 * 1000;
const OIDC_TIMEOUT_MS = 10_000;
const discovered = new Map();
export const DEFAULT_PROVIDER = "oidc";

/** The fields of `provider` in the `oidc` connection (`unknown_provider` when it has none). */
function providerFields(ctx, provider) {
  const all = ctx?.connections?.oidc ?? {};
  if (provider === DEFAULT_PROVIDER) return all;
  const prefix = `${provider}.`;
  const fields = {};
  if (/^[a-z0-9][a-z0-9_-]{0,31}$/.test(provider)) {
    for (const [key, value] of Object.entries(all)) if (key.startsWith(prefix)) fields[key.slice(prefix.length)] = value;
  }
  if (Object.keys(fields).length === 0) {
    fail("unknown_provider", `No OpenID Connect provider "${provider.slice(0, 40)}": give the oidc connection ${provider.slice(0, 40)}.issuer, .clientId and .redirectUri.`);
  }
  return fields;
}

/** The `oidc` connection's provider `provider` (default `oidc`), checked: `oidc_not_configured` when a field is missing. */
export function oidcConfig(ctx, provider) {
  const name = provider == null || provider === "" ? DEFAULT_PROVIDER : String(provider);
  const conn = providerFields(ctx, name);
  const issuer = String(conn.issuer ?? "").replace(/\/+$/, "");
  const clientId = String(conn.clientId ?? "");
  const redirectUri = String(conn.redirectUri ?? "");
  if (!/^https?:\/\//.test(issuer) || !clientId || !/^https?:\/\//.test(redirectUri)) {
    fail("oidc_not_configured", `The oidc connection needs issuer, clientId and redirectUri for provider ${name} (blokctl connection add).`);
  }
  const scopes = String(conn.scopes ?? "openid email profile");
  const endpoints = [conn.authorizationEndpoint, conn.tokenEndpoint, conn.jwksUri];
  if (endpoints.some((e) => e != null) && !endpoints.every((e) => /^https?:\/\//.test(String(e ?? "")))) {
    fail("oidc_not_configured", "The oidc connection gives authorizationEndpoint, tokenEndpoint and jwksUri together, or none of them.");
  }
  const meta = endpoints[0] == null ? null : {
    issuer, authorization_endpoint: String(endpoints[0]), token_endpoint: String(endpoints[1]), jwks_uri: String(endpoints[2]),
  };
  return { provider: name, issuer, clientId, clientSecret: conn.clientSecret ? String(conn.clientSecret) : null, redirectUri, scopes, meta };
}

/** GETs a JSON document of the provider (`oidc_unreachable` when it does not answer one). */
export async function oidcJson(url, init = {}) {
  let res;
  try {
    res = await fetch(url, { ...init, redirect: "manual", signal: AbortSignal.timeout(OIDC_TIMEOUT_MS) });
  } catch (err) {
    fail("oidc_unreachable", `The identity provider did not answer ${new URL(url).origin}: ${err?.message ?? err}`);
  }
  const body = await res.json().catch(() => null);
  if (res.status >= 400 && res.status < 500 && res.status !== 408 && res.status !== 429) {
    fail("oidc_refused", `The identity provider refused (${res.status}${body?.error ? `: ${body.error}` : ""}).`);
  }
  if (!res.ok || body === null || typeof body !== "object") {
    fail("oidc_unreachable", `The identity provider answered ${res.status} at ${new URL(url).origin}.`);
  }
  return body;
}

/** The provider's metadata: the connection's endpoints, else `/.well-known/openid-configuration`, whose issuer must be the one configured. */
export async function discover(cfg, now = Date.now()) {
  if (cfg.meta) return cfg.meta;
  const issuer = cfg.issuer;
  const hit = discovered.get(issuer);
  if (hit && hit.until > now) return hit.meta;
  const meta = await oidcJson(`${issuer}/.well-known/openid-configuration`);
  if (String(meta.issuer ?? "").replace(/\/+$/, "") !== issuer || !meta.authorization_endpoint || !meta.token_endpoint || !meta.jwks_uri) {
    fail("oidc_refused", "The provider's discovery document names another issuer or lacks its endpoints.");
  }
  discovered.set(issuer, { meta, until: now + DISCOVERY_TTL_MS });
  return meta;
}

export const base64url = (bytes) => Buffer.from(bytes).toString("base64url");
export const pkceChallenge = (verifier) => createHash("sha256").update(verifier).digest("base64url");
