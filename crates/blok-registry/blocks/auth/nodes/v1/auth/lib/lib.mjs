// @blok/auth shared code (module auth/lib@1): the one session format every sign-in path uses
// (password, code, magic link, API-key owners, and later OAuth and passkeys), plus TOTP.
// Rows live in the project database (`ctx.sql`); the tables come from migrations/blok_auth*.sql.
import { createHash, createHmac, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";

// The access token expires soon; the refresh token renews it until the session ends (ADR 0030).
export const ACCESS_TTL_SECONDS = 15 * 60;
export const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60;
// The password hash of a user made without a password: no password ever verifies against it.
export const NO_PASSWORD = "!";

export const sha256 = (text) => createHash("sha256").update(text).digest("hex");
// The host gives every call its start time as `ctx.now` (ms since 1970; a test file's "clock" fixes
// it); an older host gives none, and the real time is used.
export const nowMs = (ctx) => (Number.isFinite(ctx?.now) ? ctx.now : Date.now());
export const nowSeconds = (ctx) => Math.floor(nowMs(ctx) / 1000);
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

// `dev:` tokens are accepted only by `blokctl dev`; `blokctl serve` rejects them.
export function accessToken(ctx, user, now) {
  const jwt = ctx?.connections?.jwt;
  if (!jwt?.secret) return `dev:${user.id}`;
  const claims = { sub: user.id, email: user.email, iat: now, exp: now + ACCESS_TTL_SECONDS };
  if (jwt.issuer) claims.iss = jwt.issuer;
  if (jwt.audience) claims.aud = jwt.audience;
  return signHs256Jwt(jwt.secret, claims);
}

/**
 * Writes one refresh token of a session (`familyId`) and answers the session: a 15-minute access
 * token and a single-use refresh token, of which only the SHA-256 is stored. A new sign-in passes
 * a new family and `now + SESSION_TTL_SECONDS`; a refresh keeps both.
 */
export async function openSession(ctx, user, familyId, sessionEndsAt, now) {
  const refreshToken = newSecret("rt_");
  await ctx.sql(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES ($1, $2, $3, $4, $5)",
    [sha256(refreshToken), familyId, user.id, sessionEndsAt, now],
  );
  return { userId: user.id, token: accessToken(ctx, user, now), expiresIn: ACCESS_TTL_SECONDS, refreshToken };
}

/** A new session (a new family, 30 days) for a user already verified. */
export function signIn(ctx, user, now) {
  return openSession(ctx, user, randomUUID(), now + SESSION_TTL_SECONDS, now);
}

export async function userById(ctx, id) {
  return (await ctx.sql("SELECT id, email, password_hash FROM blok_auth_users WHERE id = $1", [id])).rows[0];
}

export async function userByEmail(ctx, email) {
  return (await ctx.sql("SELECT id, email, password_hash FROM blok_auth_users WHERE email = $1", [email])).rows[0];
}

/**
 * Makes the user of `email` with `passwordHash` unless one exists; answers the row and whether it
 * is new. Another replica may make the same e-mail at the same moment: both read the one row back.
 */
export async function createUser(ctx, email, passwordHash, adapter) {
  const { rowsAffected } = await ctx.sql(
    "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (email) DO NOTHING",
    [newId("usr_"), email, passwordHash, adapter, new Date(nowMs(ctx)).toISOString()],
  );
  return { user: await userByEmail(ctx, email), created: rowsAffected === 1 };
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

/**
 * Spends a TOTP code of `userId`: the step must be newer than the last one used (a code works
 * once), checked and recorded in one statement so two requests cannot both use it.
 */
export async function spendTotp(ctx, row, code, now) {
  const step = matchTotp(row.secret, code, now);
  if (step === null) return false;
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_totp SET last_step = $1, confirmed_at = COALESCE(confirmed_at, $2) WHERE user_id = $3 AND (last_step IS NULL OR last_step < $1)",
    [step, now, row.user_id],
  );
  return rowsAffected === 1;
}

/**
 * The second factor at sign-in: a user with a confirmed TOTP must give a valid, unused code
 * (`totp_required` without one, `invalid_totp` for a wrong or reused one). Others pass.
 */
export async function requireSecondFactor(ctx, userId, code, now) {
  const row = (
    await ctx.sql("SELECT user_id, secret FROM blok_auth_totp WHERE user_id = $1 AND confirmed_at IS NOT NULL", [userId])
  ).rows[0];
  if (!row) return;
  if (code == null || code === "") fail("totp_required", "Enter the code from your authenticator app.");
  if (!(await spendTotp(ctx, row, code, now))) fail("invalid_totp", "The authenticator code is wrong or was already used.");
}
