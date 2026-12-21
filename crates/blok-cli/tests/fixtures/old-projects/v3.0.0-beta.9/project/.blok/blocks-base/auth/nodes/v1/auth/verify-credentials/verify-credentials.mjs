// Official @blok/auth credential verifier (adapter: sql).
// Users live in the project database (`ctx.sql`), shared by every replica of the server.
// Uses salted scrypt password hashing + timing-safe compare + HS256 JWT signing.
// Unknown emails are refused unless the workflow step passes `allowSignup: true`.
// A session is a short access token plus a single-use refresh token (`auth/refresh@1`).
import { createHash, createHmac, randomBytes, randomUUID, scryptSync, timingSafeEqual } from "node:crypto";

// The access token expires soon; the refresh token renews it until the session ends (ADR 0030).
const ACCESS_TTL_SECONDS = 15 * 60;
const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60;

const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_auth_users (
      id TEXT PRIMARY KEY,
      email TEXT NOT NULL UNIQUE,
      password_hash TEXT NOT NULL,
      adapter TEXT NOT NULL,
      created_at TEXT NOT NULL
    )`,
  },
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_auth_refresh_tokens (
      token_hash TEXT PRIMARY KEY,
      family_id TEXT NOT NULL,
      user_id TEXT NOT NULL,
      expires_at BIGINT NOT NULL,
      used_at BIGINT,
      revoked_at BIGINT,
      created_at BIGINT NOT NULL
    )`,
  },
];
let schemaReady;

// Once per worker; replicas creating the table at once take turns on the host.
function ensureSchema(ctx) {
  schemaReady ??= ctx.sql(SCHEMA).catch((err) => {
    schemaReady = undefined;
    throw err;
  });
  return schemaReady;
}

function hashPassword(password) {
  const salt = randomBytes(16).toString("hex");
  return `scrypt$${salt}$${scryptSync(password, salt, 32).toString("hex")}`;
}

// Compared against when the email is unknown, so a refusal costs the same scrypt work.
const UNKNOWN_USER_HASH = hashPassword(randomBytes(16).toString("hex"));

function verifyPassword(password, stored) {
  const parts = String(stored).split("$");
  if (parts.length !== 3 || parts[0] !== "scrypt") return false;
  const expected = Buffer.from(parts[2], "hex");
  const actual = scryptSync(password, parts[1], 32);
  return expected.length === actual.length && timingSafeEqual(expected, actual);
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
function accessToken(ctx, user, now) {
  const jwt = ctx?.connections?.jwt;
  if (!jwt?.secret) return `dev:${user.id}`;
  const claims = { sub: user.id, email: user.email, iat: now, exp: now + ACCESS_TTL_SECONDS };
  if (jwt.issuer) claims.iss = jwt.issuer;
  if (jwt.audience) claims.aud = jwt.audience;
  return signHs256Jwt(jwt.secret, claims);
}

const sha256 = (text) => createHash("sha256").update(text).digest("hex");

// The refresh token is random and single-use; only its SHA-256 is stored.
async function issueSession(ctx, user, familyId, sessionEndsAt, now) {
  const refreshToken = `rt_${randomBytes(32).toString("base64url")}`;
  await ctx.sql(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES ($1, $2, $3, $4, $5)",
    [sha256(refreshToken), familyId, user.id, sessionEndsAt, now],
  );
  return { userId: user.id, token: accessToken(ctx, user, now), expiresIn: ACCESS_TTL_SECONDS, refreshToken };
}

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  throw err;
}

export default async function execute(input, ctx) {
  const email = String(input.email || "").trim().toLowerCase();
  const password = String(input.password || "");
  if (!email.includes("@") || password.length < 8) {
    fail("invalid_credentials", "Valid email and password (min 8 chars) required.");
  }
  await ensureSchema(ctx);
  const findUser = async () =>
    (await ctx.sql("SELECT id, email, password_hash FROM blok_auth_users WHERE email = $1", [email])).rows[0];
  let row = await findUser();
  let created = false;
  if (!row && input.allowSignup === true) {
    const id = `usr_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
    // Another replica may sign the same email up at the same moment: both read the one row back.
    const { rowsAffected } = await ctx.sql(
      "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (email) DO NOTHING",
      [id, email, hashPassword(password), "sql", new Date().toISOString()],
    );
    created = rowsAffected === 1;
    row = await findUser();
  }
  if (!row) {
    verifyPassword(password, UNKNOWN_USER_HASH);
    fail("invalid_credentials", "Invalid email or password.");
  } else if (!created && !verifyPassword(password, row.password_hash)) {
    fail("invalid_credentials", "Invalid email or password.");
  }

  const now = Math.floor(Date.now() / 1000);
  return issueSession(ctx, row, randomUUID(), now + SESSION_TTL_SECONDS, now);
}
