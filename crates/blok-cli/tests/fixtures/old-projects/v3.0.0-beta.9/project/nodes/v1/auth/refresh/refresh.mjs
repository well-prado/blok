// Official @blok/auth refresh (adapter: sql).
// Exchanges a refresh token for a new access token and a new refresh token. Each refresh token
// works once: presenting a spent one again (a stolen or replayed token) more than
// REUSE_GRACE_SECONDS after its use ends its whole session.
// A session never outlives the 30 days `auth/verify-credentials@1` gives it at sign-in.
import { createHash, createHmac, randomBytes } from "node:crypto";

const ACCESS_TTL_SECONDS = 15 * 60;
const REUSE_GRACE_SECONDS = 10;

const SCHEMA = [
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
  const presented = String(input.refreshToken || "");
  if (!presented.startsWith("rt_")) fail("invalid_refresh_token", "Sign in again.");
  await ensureSchema(ctx);
  const now = Math.floor(Date.now() / 1000);
  const hash = sha256(presented);
  // Spends the token: of two refreshes racing on any replicas, exactly one wins.
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_refresh_tokens SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > $1",
    [now, hash],
  );
  const { rows } = await ctx.sql(
    "SELECT family_id, user_id, expires_at, used_at FROM blok_auth_refresh_tokens WHERE token_hash = $1",
    [hash],
  );
  const spent = rows[0];
  if (rowsAffected !== 1) {
    // Two tabs refreshing at once spend the same token: within the grace the loser is only refused.
    if (spent && spent.used_at != null && now - Number(spent.used_at) > REUSE_GRACE_SECONDS) {
      await ctx.sql(
        "UPDATE blok_auth_refresh_tokens SET revoked_at = $1 WHERE family_id = $2 AND revoked_at IS NULL",
        [now, spent.family_id],
      );
    }
    fail("invalid_refresh_token", "Sign in again.");
  }
  const user = (await ctx.sql("SELECT id, email FROM blok_auth_users WHERE id = $1", [spent.user_id])).rows[0];
  if (!user) fail("invalid_refresh_token", "Sign in again.");
  return issueSession(ctx, user, spent.family_id, Number(spent.expires_at), now);
}
