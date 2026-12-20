//! The `sql` adapter of the official blocks (ADR 0020): handlers keep their rows in the project
//! database through `ctx.sql` (the server's own `DATABASE_URL`, `.blok/dev.sqlite` in dev), so
//! replicas share them and a new container keeps them. No driver, no `db` connection: contracts
//! declare `effects: ["db"]`, which is what lends `ctx.sql` to the node.
//!
//! Tables use portable `TEXT`/`BIGINT` columns and `$1, $2, …` placeholders (SQLite and Postgres).
//! A block's tables come from the migrations it ejects (`migrations/blok_<slug>.sql`, numbered at
//! `add block`; ADR 0042): billing, notifications, webhooks and teams handlers run no DDL. The auth
//! handlers still create their tables once per worker (under the host's advisory lock on Postgres).

pub(crate) const AUTH_VERIFY_HANDLER: &str = r#"// Official @blok/auth credential verifier (adapter: {{ADAPTER}}).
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
      [id, email, hashPassword(password), "{{ADAPTER}}", new Date().toISOString()],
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
"#;

pub(crate) const AUTH_REFRESH_HANDLER: &str = r#"// Official @blok/auth refresh (adapter: {{ADAPTER}}).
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
"#;

pub(crate) const AUTH_PROFILE_HANDLER: &str = r#"// Official @blok/auth profile loader (adapter: {{ADAPTER}}).
// Reads the user from the project database (`ctx.sql`), shared by every replica of the server.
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

export default async function execute(input, ctx) {
  await ensureSchema(ctx);
  const { rows } = await ctx.sql("SELECT id, adapter FROM blok_auth_users WHERE id = $1", [input.subject]);
  if (!rows[0]) throw unknownUser();
  return { subject: rows[0].id, adapter: rows[0].adapter };
}

// A valid token whose user is gone (deleted, or signed by something else): the client should sign in again.
function unknownUser() {
  const err = new Error("No user matches this token.");
  err.code = "unknown_user";
  return err;
}
"#;

pub(crate) const AUTH_VERIFY_CONTRACT: &str = r#"{
  "id": "auth/verify-credentials@1",
  "description": "Verifies email/password credentials against the users in the project database ({{ADAPTER}} adapter). Unknown emails are refused unless the step passes allowSignup: true. Returns a 15-minute access token and a single-use refresh token (auth/refresh@1) for a 30-day session. Bind the jwt connection (secret = BLOK_JWT_SECRET) to issue HS256 tokens; without it only `blokctl dev` accepts the returned dev: token.",
  "input": {
    "type": "object",
    "properties": {
      "email": { "type": "string" },
      "password": { "type": "string" },
      "allowSignup": { "type": "boolean" }
    },
    "required": ["email", "password"]
  },
  "output": {
    "type": "object",
    "properties": {
      "userId": { "type": "string" },
      "token": { "type": "string" },
      "expiresIn": { "type": "integer" },
      "refreshToken": { "type": "string" }
    },
    "required": ["userId", "token", "expiresIn", "refreshToken"],
    "additionalProperties": false
  },
  "errors": ["invalid_credentials"],
  "effects": ["db"],
  "connections": {
    "jwt": { "provider": "jwt", "optional": true }
  }
}
"#;

pub(crate) const AUTH_REFRESH_CONTRACT: &str = r#"{
  "id": "auth/refresh@1",
  "description": "Exchanges a refresh token for a new access token and a new refresh token, in the project database ({{ADAPTER}} adapter). Each refresh token works once; presenting a spent one ends its whole session. A session lasts 30 days from sign-in.",
  "input": {
    "type": "object",
    "properties": { "refreshToken": { "type": "string" } },
    "required": ["refreshToken"]
  },
  "output": {
    "type": "object",
    "properties": {
      "userId": { "type": "string" },
      "token": { "type": "string" },
      "expiresIn": { "type": "integer" },
      "refreshToken": { "type": "string" }
    },
    "required": ["userId", "token", "expiresIn", "refreshToken"],
    "additionalProperties": false
  },
  "errors": ["invalid_refresh_token"],
  "effects": ["db"],
  "connections": {
    "jwt": { "provider": "jwt", "optional": true }
  }
}
"#;

pub(crate) const AUTH_PROFILE_CONTRACT: &str = r#"{
  "id": "auth/profile@1",
  "description": "Loads the authenticated user profile from the project database ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "subject": { "type": "string" } },
    "required": ["subject"]
  },
  "output": {
    "type": "object",
    "properties": { "subject": { "type": "string" }, "adapter": { "type": "string" } },
    "required": ["subject", "adapter"],
    "additionalProperties": false
  },
  "errors": ["unknown_user"],
  "effects": ["db"]
}
"#;

pub(crate) const AUTH_LOGIN_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "AuthLogin",
  "description": "Signs in a user using the {{ADAPTER}} auth block.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/login", "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_credentials": 401 } }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/verify-credentials@1",
      "inputs": {
        "email": "${request.body.email}",
        "password": "${request.body.password}",
        "allowSignup": false
      },
      "connect": { "jwt": "jwt" }
    }
  ]
}
"#;

pub(crate) const AUTH_REFRESH_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "AuthRefresh",
  "description": "Renews a session: a new access token and a new refresh token ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/refresh", "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_refresh_token": 401 } }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/refresh@1",
      "inputs": { "refreshToken": "${request.body.refreshToken}" },
      "connect": { "jwt": "jwt" }
    }
  ]
}
"#;

pub(crate) const AUTH_ME_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "AuthMe",
  "description": "Returns the currently authenticated principal ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "GET", "path": "/auth/me", "auth": { "mode": "required" }, "errors": { "unknown_user": 401 } }
  },
  "steps": [
    {
      "name": "me",
      "node": "auth/profile@1",
      "inputs": { "subject": "${auth.subject}" }
    }
  ]
}
"#;

// Blocks whose sources live as files under `blocks/<slug>/`, the tree the app gets (ADR 0042).
pub(crate) const BILLING_MIGRATION: &str =
    include_str!("../blocks/billing/migrations/blok_billing.sql");
pub(crate) const NOTIF_MIGRATION: &str =
    include_str!("../blocks/notifications/migrations/blok_notifications.sql");
pub(crate) const WEBHOOK_MIGRATION: &str =
    include_str!("../blocks/webhooks/migrations/blok_webhooks.sql");
pub(crate) const TEAMS_MIGRATION: &str = include_str!("../blocks/teams/migrations/blok_teams.sql");
pub(crate) const BILLING_INVOICE_HANDLER: &str =
    include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.mjs");
pub(crate) const BILLING_INVOICE_CONTRACT: &str =
    include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.contract.json");
pub(crate) const BILLING_CHECKOUT_WORKFLOW: &str =
    include_str!("../blocks/billing/workflows/v1/billing/checkout/checkout.json");
pub(crate) const NOTIF_DISPATCH_HANDLER: &str =
    include_str!("../blocks/notifications/nodes/v1/notifications/dispatch/dispatch.mjs");
pub(crate) const NOTIF_DISPATCH_CONTRACT: &str =
    include_str!("../blocks/notifications/nodes/v1/notifications/dispatch/dispatch.contract.json");
pub(crate) const NOTIF_SEND_WORKFLOW: &str =
    include_str!("../blocks/notifications/workflows/v1/notifications/send/send.json");
pub(crate) const QUEUE_ENQUEUE_HANDLER: &str =
    include_str!("../blocks/queue/nodes/v1/queue/enqueue/enqueue.mjs");
pub(crate) const QUEUE_ENQUEUE_CONTRACT: &str =
    include_str!("../blocks/queue/nodes/v1/queue/enqueue/enqueue.contract.json");
pub(crate) const QUEUE_ENQUEUE_WORKFLOW: &str =
    include_str!("../blocks/queue/workflows/v1/queue/enqueue/enqueue.json");
pub(crate) const WEBHOOK_DELIVER_HANDLER: &str =
    include_str!("../blocks/webhooks/nodes/v1/webhooks/deliver/deliver.mjs");
pub(crate) const WEBHOOK_DELIVER_CONTRACT: &str =
    include_str!("../blocks/webhooks/nodes/v1/webhooks/deliver/deliver.contract.json");
pub(crate) const WEBHOOK_DELIVER_WORKFLOW: &str =
    include_str!("../blocks/webhooks/workflows/v1/webhooks/deliver/deliver.json");
pub(crate) const TEAMS_CREATE_HANDLER: &str =
    include_str!("../blocks/teams/nodes/v1/teams/create/create.mjs");
pub(crate) const TEAMS_CREATE_CONTRACT: &str =
    include_str!("../blocks/teams/nodes/v1/teams/create/create.contract.json");
pub(crate) const TEAMS_CREATE_WORKFLOW: &str =
    include_str!("../blocks/teams/workflows/v1/teams/create/create.json");
