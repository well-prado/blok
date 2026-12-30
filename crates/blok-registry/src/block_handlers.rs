//! Production-grade, zero-dependency Node.js/Bun portable handlers for the official Layer 2 blocks.
//!
//! Each ejected `.mjs` handler uses only standard runtime built-ins (`node:crypto`, `node:fs`,
//! `node:path`, `node:url`, `bun:sqlite` / `node:sqlite`, `fetch`) so it runs immediately in both
//! Bun and Node.js 22+ with zero `npm install` step and real SQLite WAL persistence.

pub(crate) const AUTH_VERIFY_HANDLER: &str = r#"// Official @blok/auth credential verifier (adapter: {{ADAPTER}}).
// Uses salted scrypt password hashing + timing-safe compare + HS256 JWT signing.
// Unknown emails are refused unless the workflow step passes `allowSignup: true`.
// A session is a short access token plus a single-use refresh token (`auth/refresh@1`).
import { createHash, createHmac, randomBytes, randomUUID, scryptSync, timingSafeEqual } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
// The access token expires soon; the refresh token renews it until the session ends (ADR 0030).
const ACCESS_TTL_SECONDS = 15 * 60;
const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60;
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_auth_users (
      id TEXT PRIMARY KEY,
      email TEXT NOT NULL UNIQUE,
      password_hash TEXT NOT NULL,
      adapter TEXT NOT NULL,
      created_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS blok_auth_refresh_tokens (
      token_hash TEXT PRIMARY KEY,
      family_id TEXT NOT NULL,
      user_id TEXT NOT NULL,
      expires_at INTEGER NOT NULL,
      used_at INTEGER,
      revoked_at INTEGER,
      created_at INTEGER NOT NULL
    );
  `);
  cachedDb = db;
  return db;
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
function issueSession(ctx, db, user, familyId, sessionEndsAt, now) {
  const refreshToken = `rt_${randomBytes(32).toString("base64url")}`;
  db.prepare(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
  ).run(sha256(refreshToken), familyId, user.id, sessionEndsAt, now);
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
  const db = await openDb(ctx);
  let row = db.prepare("SELECT id, email, password_hash FROM blok_auth_users WHERE email = ?").get(email);
  if (!row && input.allowSignup === true) {
    const id = `usr_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
    db.prepare(
      "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES (?, ?, ?, ?, ?)",
    ).run(id, email, hashPassword(password), "{{ADAPTER}}", new Date().toISOString());
    row = { id, email };
  } else if (!row) {
    verifyPassword(password, UNKNOWN_USER_HASH);
    fail("invalid_credentials", "Invalid email or password.");
  } else if (!verifyPassword(password, row.password_hash)) {
    fail("invalid_credentials", "Invalid email or password.");
  }

  const now = Math.floor(Date.now() / 1000);
  return issueSession(ctx, db, row, randomUUID(), now + SESSION_TTL_SECONDS, now);
}
"#;

pub(crate) const AUTH_REFRESH_HANDLER: &str = r#"// Official @blok/auth refresh (adapter: {{ADAPTER}}).
// Exchanges a refresh token for a new access token and a new refresh token. Each refresh token
// works once: presenting a spent one again (a stolen or replayed token) more than
// REUSE_GRACE_SECONDS after its use ends its whole session.
// A session never outlives the 30 days `auth/verify-credentials@1` gives it at sign-in.
import { createHash, createHmac, randomBytes } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
const ACCESS_TTL_SECONDS = 15 * 60;
const REUSE_GRACE_SECONDS = 10;
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_auth_refresh_tokens (
      token_hash TEXT PRIMARY KEY,
      family_id TEXT NOT NULL,
      user_id TEXT NOT NULL,
      expires_at INTEGER NOT NULL,
      used_at INTEGER,
      revoked_at INTEGER,
      created_at INTEGER NOT NULL
    );
  `);
  cachedDb = db;
  return db;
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
function issueSession(ctx, db, user, familyId, sessionEndsAt, now) {
  const refreshToken = `rt_${randomBytes(32).toString("base64url")}`;
  db.prepare(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
  ).run(sha256(refreshToken), familyId, user.id, sessionEndsAt, now);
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
  const db = await openDb(ctx);
  // One transaction: another process ends the session before it, or finds the new token after it.
  db.exec("BEGIN IMMEDIATE");
  let session;
  try {
    session = renew(ctx, db, sha256(presented), Math.floor(Date.now() / 1000));
    db.exec("COMMIT");
  } catch (err) {
    db.exec("ROLLBACK");
    throw err;
  }
  if (!session) fail("invalid_refresh_token", "Sign in again.");
  return session;
}

// The next session of the token `hash`, or null when it is refused.
function renew(ctx, db, hash, now) {
  // Spends the token: of two refreshes racing on this file, exactly one wins. A session with a token
  // already ended is over, also when an older release left another of its tokens live.
  const { changes } = db.prepare(
    `UPDATE blok_auth_refresh_tokens SET used_at = ? WHERE token_hash = ? AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?
      AND NOT EXISTS (SELECT 1 FROM blok_auth_refresh_tokens ended WHERE ended.family_id = blok_auth_refresh_tokens.family_id AND ended.revoked_at IS NOT NULL)`,
  ).run(now, hash, now);
  const spent = db.prepare(
    "SELECT family_id, user_id, expires_at, used_at FROM blok_auth_refresh_tokens WHERE token_hash = ?",
  ).get(hash);
  if (Number(changes) !== 1) {
    // Two tabs refreshing at once spend the same token: within the grace the loser is only refused.
    if (spent && spent.used_at != null && now - Number(spent.used_at) > REUSE_GRACE_SECONDS) {
      db.prepare("UPDATE blok_auth_refresh_tokens SET revoked_at = ? WHERE family_id = ? AND revoked_at IS NULL")
        .run(now, spent.family_id);
    }
    return null;
  }
  const user = db.prepare("SELECT id, email FROM blok_auth_users WHERE id = ?").get(spent.user_id);
  return user ? issueSession(ctx, db, user, spent.family_id, Number(spent.expires_at), now) : null;
}
"#;

pub(crate) const AUTH_PROFILE_HANDLER: &str = r#"// Official @blok/auth profile loader (adapter: {{ADAPTER}}).
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_auth_users (
      id TEXT PRIMARY KEY,
      email TEXT NOT NULL UNIQUE,
      password_hash TEXT NOT NULL,
      adapter TEXT NOT NULL,
      created_at TEXT NOT NULL
    );
  `);
  cachedDb = db;
  return db;
}

export default async function execute(input, ctx) {
  const db = await openDb(ctx);
  const row = db.prepare("SELECT id, adapter FROM blok_auth_users WHERE id = ?").get(input.subject);
  if (!row) {
    // A valid token whose user is gone (deleted, or signed by something else): sign in again.
    const err = new Error("No user matches this token.");
    err.code = "unknown_user";
    throw err;
  }
  return { subject: row.id, adapter: row.adapter };
}
"#;

pub(crate) const BILLING_INVOICE_HANDLER: &str = r#"// Official @blok/billing durable invoice recorder (adapter: {{ADAPTER}}).
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_invoices (
      id TEXT PRIMARY KEY,
      amount_cents INTEGER NOT NULL,
      currency TEXT NOT NULL,
      status TEXT NOT NULL,
      adapter TEXT NOT NULL,
      created_at TEXT NOT NULL
    );
  `);
  cachedDb = db;
  return db;
}

export default async function execute(input, ctx) {
  const amount = Number(input.amount);
  if (!Number.isInteger(amount) || amount <= 0) {
    const err = new Error("Invoice amount must be a positive integer (in minor currency units).");
    err.code = "invalid_input";
    throw err;
  }
  const currency = String(input.currency || "USD").trim().toUpperCase().slice(0, 3);
  const invoiceId = `inv_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const db = await openDb(ctx);
  db.prepare(
    "INSERT INTO blok_invoices (id, amount_cents, currency, status, adapter, created_at) VALUES (?, ?, ?, 'recorded', ?, ?)",
  ).run(invoiceId, amount, currency, "{{ADAPTER}}", new Date().toISOString());
  return { invoiceId };
}
"#;

pub(crate) const NOTIF_DISPATCH_HANDLER: &str = r#"// Official @blok/notifications dispatcher (adapter: {{ADAPTER}}).
// Persists alerts durably in SQLite and dispatches live HTTP webhook alerts when recipient is a URL.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { lookup } from "node:dns/promises";
import { isIP } from "node:net";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_notifications (
      id TEXT PRIMARY KEY,
      recipient TEXT NOT NULL,
      message TEXT NOT NULL,
      channel TEXT NOT NULL,
      delivered INTEGER NOT NULL,
      created_at TEXT NOT NULL
    );
  `);
  cachedDb = db;
  return db;
}

// The receiver must be on the public internet: a webhook URL comes from a user, so it must not
// reach the server's own network (cloud metadata at 169.254.169.254, loopback, private ranges).
// BLOK_HTTP_ALLOW_PRIVATE=1 (or, for webhooks, the connection field allowPrivate=true) lets
// loopback and private addresses through, for local receivers in dev; metadata and link-local
// addresses are always refused. Redirects are not followed.
async function assertPublicUrl(raw, allowPrivate = false) {
  const host = new URL(raw).hostname.replace(/^\[|\]$/g, "");
  const found = isIP(host) ? [{ address: host }] : await lookup(host, { all: true, verbatim: true });
  const flag = (v) => ["1", "true"].includes(String(v ?? "").trim());
  const open = allowPrivate || flag(process.env.BLOK_HTTP_ALLOW_PRIVATE);
  for (const { address } of found) {
    const kind = addressKind(address);
    if (kind === "metadata" || (kind === "private" && !open)) {
      const err = new Error(`${host} resolves to ${address}, inside the server's own network: only public receivers are called`);
      err.code = "invalid_input";
      throw err;
    }
  }
}

function addressKind(address) {
  let a = address.toLowerCase().replace(/%.*$/, "");
  a = embeddedIpv4(a) ?? a;
  if (isIP(a) === 4) {
    const [p, q, r] = a.split(".").map(Number);
    if (p === 0 || p === 169 && q === 254 || p === 100 && q >= 64 && q < 128 || a === "168.63.129.16" || p >= 224) return "metadata";
    if (p === 127 || p === 10 || p === 172 && q >= 16 && q < 32 || p === 192 && q === 168 || p === 192 && q === 0 && r === 0) return "private";
    return "public";
  }
  if (a === "::" || /^fe[89ab]/.test(a) || /^ff/.test(a)) return "metadata";
  if (a === "::1" || /^f[cd]/.test(a) || /^fec/.test(a)) return "private";
  return "public";
}

// The IPv4 address an IPv6 one carries, which a dual-stack socket or a NAT64 gateway reaches:
// mapped (::ffff:a.b.c.d, which URL parsing writes ::ffff:7f00:1), compatible (::a.b.c.d) and
// NAT64 (64:ff9b::/96, 64:ff9b:1::/48).
function embeddedIpv4(a) {
  if (isIP(a) !== 6) return null;
  const dotted = a.match(/^(.*:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
  if (dotted) {
    const [p, q, r, t] = dotted.slice(2).map(Number);
    a = `${dotted[1]}${((p << 8) | q).toString(16)}:${((r << 8) | t).toString(16)}`;
  }
  const [left, right] = a.includes("::") ? a.split("::") : [a, null];
  const head = left ? left.split(":") : [];
  const tail = right ? right.split(":") : [];
  const fill = right === null ? [] : Array(8 - head.length - tail.length).fill("0");
  const h = [...head, ...fill, ...tail].map((x) => parseInt(x, 16));
  const zeros = (from, to) => h.slice(from, to).every((x) => x === 0);
  const mapped = zeros(0, 5) && h[5] === 0xffff;
  const compatible = zeros(0, 6) && (h[6] !== 0 || h[7] > 1);
  const nat64 = h[0] === 0x64 && h[1] === 0xff9b && (zeros(2, 6) || h[2] === 1);
  if (!mapped && !compatible && !nat64) return null;
  return [h[6] >> 8, h[6] & 255, h[7] >> 8, h[7] & 255].join(".");
}

export default async function execute(input, ctx) {
  const recipient = String(input.recipient || "").trim();
  const message = String(input.message || "");
  const isWebhook = /^https?:\/\//i.test(recipient);
  let delivered = true;

  if (isWebhook) {
    await assertPublicUrl(recipient);
    const res = await fetch(recipient, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ recipient, message, sentAt: new Date().toISOString() }),
      signal: AbortSignal.timeout(5000),
      redirect: "manual",
    });
    delivered = res.ok;
  }

  const db = await openDb(ctx);
  db.prepare(
    "INSERT INTO blok_notifications (id, recipient, message, channel, delivered, created_at) VALUES (?, ?, ?, ?, ?, ?)",
  ).run(randomUUID(), recipient, message, isWebhook ? "webhook" : "{{ADAPTER}}", delivered ? 1 : 0, new Date().toISOString());
  return { delivered };
}
"#;

pub(crate) const QUEUE_ENQUEUE_HANDLER: &str = r#"// Official @blok/queue durable job producer (adapter: {{ADAPTER}}).
// Inserts jobs directly into Blok 3's canonical `blok_dispatch` table so `blokctl serve --workers`
// claims and executes them durably with retries and concurrency leases.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDispatchDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/dev.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_dispatch (
      id TEXT PRIMARY KEY,
      queue TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      status TEXT NOT NULL,
      claimed_by TEXT,
      lease_until_ms BIGINT,
      attempts BIGINT NOT NULL,
      created_at_ms BIGINT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_blok_dispatch_queue
      ON blok_dispatch (queue, status, created_at_ms);
  `);
  cachedDb = db;
  return db;
}

export default async function execute(input, ctx) {
  const queue = String(input.queue || "").trim();
  if (!queue) {
    const err = new Error("Queue name is required.");
    err.code = "invalid_input";
    throw err;
  }
  const jobId = `job_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const payloadJson = JSON.stringify(input.payload ?? {});
  const db = await openDispatchDb(ctx);
  db.prepare(
    "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES (?, ?, ?, 'pending', NULL, NULL, 0, ?)",
  ).run(jobId, queue, payloadJson, Date.now());
  return { jobId };
}
"#;

pub(crate) const MAIL_SEND_HANDLER: &str = r#"// Official @blok/mail transactional sender (adapter: {{ADAPTER}}).
// Sends when its `mail` connection is filled: through the Resend API with an `apiKey` (adapter
// resend), through an SMTP server with a `host` (adapter smtp, smtp.mjs beside this file). Otherwise,
// in dev, writes `.eml` outbox files under `.blok/mail-outbox/` for inspection. Under `blokctl serve`
// (BLOK_MODE "serve") an empty connection fails with `mail_not_configured`, so production mail never
// vanishes into a file; under `blokctl test` (BLOK_MODE "test") nothing is written to the project.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

export default async function execute(input, ctx) {
  const to = String(input.to || "").trim();
  if (!to.includes("@")) {
    const err = new Error("Valid recipient email address required.");
    err.code = "invalid_input";
    throw err;
  }
  const subject = String(input.subject || "");
  const template = String(input.template || "default");
  const from = ctx?.connections?.mail?.from || "no-reply@blok.local";
  // The caller's own body (render/template@1 writes one); the template's name only when it gives none.
  const text = input.text || undefined;
  const html = input.html || (text ? undefined : `<html><body><h1>${escapeHtml(subject)}</h1><p>Template: ${escapeHtml(template)}</p></body></html>`);
  const replyTo = input.replyTo || undefined;

  const apiKey = ctx?.connections?.mail?.apiKey;
  if (apiKey && "{{ADAPTER}}" === "resend") {
    const headers = { authorization: `Bearer ${apiKey}`, "content-type": "application/json" };
    // Resend sends one key once in 24 h, so a step that runs again after a crash mails nobody twice.
    const key = input.idempotencyKey || ctx?.stepKey;
    if (key) headers["idempotency-key"] = String(key).slice(0, 256);
    const base = String(ctx.connections.mail.baseUrl || "https://api.resend.com").replace(/\/+$/, "");
    const res = await fetch(`${base}/emails`, {
      method: "POST",
      headers,
      body: JSON.stringify({ from, to: [to], subject, html, text, reply_to: replyTo }),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      throw new Error(`Resend API returned HTTP ${res.status}`);
    }
    const body = await res.json();
    return { messageId: body.id || `msg_${randomUUID().slice(0, 12)}` };
  }

  if ("{{ADAPTER}}" === "smtp" && ctx?.connections?.mail?.host) {
    // SMTP takes no idempotency key and has no way to ask, so a step that started before (a crash, a
    // timeout) sends nothing more: a person decides, and nobody is mailed twice.
    if ((ctx.stepStarts ?? 1) > 1) {
      throw new Error("This mail may have been sent before the step was interrupted; SMTP cannot tell, so it was not sent again.");
    }
    if (!ctx.connections.mail.from) throw new Error("The mail connection needs a from address to send over SMTP.");
    const { mailbox, sendMail, serverOf } = await import("./smtp.mjs");
    const sender = mailbox(ctx.connections.mail.from);
    const messageId = `<${randomUUID()}@${sender.address.split("@")[1]}>`;
    const mail = { from: sender, to: mailbox(to), replyTo: replyTo && mailbox(replyTo), subject, text, html, messageId };
    await sendMail(serverOf(ctx.connections.mail), { ...mail, date: new Date(ctx.now ?? Date.now()) }).catch((e) => {
      // smtp.mjs names more errors than this contract has: mail/send-template@2 passes them on.
      throw e.code === "invalid_input" ? e : new Error(e.message);
    });
    return { messageId };
  }

  const mode = process.env.BLOK_MODE;
  if (mode === "serve") {
    const err = new Error(`@blok/mail has no ${"{{ADAPTER}}" === "smtp" ? "host" : "apiKey"} in its mail connection: set it (blokctl connection add) so mail is sent.`);
    err.code = "mail_not_configured";
    throw err;
  }
  const messageId = `msg_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  if (mode === "test") return { messageId };
  const outboxDir = resolve(PROJECT_ROOT, ".blok/mail-outbox");
  mkdirSync(outboxDir, { recursive: true });
  const line = (value) => String(value).replace(/[\r\n]+/g, " ");
  const reply = replyTo ? `Reply-To: ${line(replyTo)}\r\n` : "";
  const [type, content] = html ? ["html", html] : ["plain", text];
  const eml = `Message-ID: <${messageId}@blok.local>\r\nFrom: ${line(from)}\r\nTo: ${line(to)}\r\n${reply}Subject: ${line(subject)}\r\nContent-Type: text/${type}; charset=utf-8\r\n\r\n${content}\r\n`;
  writeFileSync(resolve(outboxDir, `${messageId}.eml`), eml, "utf8");
  return { messageId };
}
"#;

pub(crate) const WEBHOOK_DELIVER_HANDLER: &str = r#"// Official @blok/webhooks HMAC-SHA256 outbound delivery handler (adapter: {{ADAPTER}}).
// Signs the payload with `X-Blok-Signature: t=<ts>,v1=<hex>` using the `webhooks` connection secret,
// POSTs via fetch, and audits in SQLite.
import { createHmac, randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { lookup } from "node:dns/promises";
import { isIP } from "node:net";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_webhook_deliveries (
      id TEXT PRIMARY KEY,
      url TEXT NOT NULL,
      event TEXT NOT NULL,
      status INTEGER NOT NULL,
      created_at TEXT NOT NULL
    );
  `);
  cachedDb = db;
  return db;
}

// The receiver must be on the public internet: a webhook URL comes from a user, so it must not
// reach the server's own network (cloud metadata at 169.254.169.254, loopback, private ranges).
// BLOK_HTTP_ALLOW_PRIVATE=1 (or, for webhooks, the connection field allowPrivate=true) lets
// loopback and private addresses through, for local receivers in dev; metadata and link-local
// addresses are always refused. Redirects are not followed.
async function assertPublicUrl(raw, allowPrivate = false) {
  const host = new URL(raw).hostname.replace(/^\[|\]$/g, "");
  const found = isIP(host) ? [{ address: host }] : await lookup(host, { all: true, verbatim: true });
  const flag = (v) => ["1", "true"].includes(String(v ?? "").trim());
  const open = allowPrivate || flag(process.env.BLOK_HTTP_ALLOW_PRIVATE);
  for (const { address } of found) {
    const kind = addressKind(address);
    if (kind === "metadata" || (kind === "private" && !open)) {
      const err = new Error(`${host} resolves to ${address}, inside the server's own network: only public receivers are called`);
      err.code = "invalid_input";
      throw err;
    }
  }
}

function addressKind(address) {
  let a = address.toLowerCase().replace(/%.*$/, "");
  a = embeddedIpv4(a) ?? a;
  if (isIP(a) === 4) {
    const [p, q, r] = a.split(".").map(Number);
    if (p === 0 || p === 169 && q === 254 || p === 100 && q >= 64 && q < 128 || a === "168.63.129.16" || p >= 224) return "metadata";
    if (p === 127 || p === 10 || p === 172 && q >= 16 && q < 32 || p === 192 && q === 168 || p === 192 && q === 0 && r === 0) return "private";
    return "public";
  }
  if (a === "::" || /^fe[89ab]/.test(a) || /^ff/.test(a)) return "metadata";
  if (a === "::1" || /^f[cd]/.test(a) || /^fec/.test(a)) return "private";
  return "public";
}

// The IPv4 address an IPv6 one carries, which a dual-stack socket or a NAT64 gateway reaches:
// mapped (::ffff:a.b.c.d, which URL parsing writes ::ffff:7f00:1), compatible (::a.b.c.d) and
// NAT64 (64:ff9b::/96, 64:ff9b:1::/48).
function embeddedIpv4(a) {
  if (isIP(a) !== 6) return null;
  const dotted = a.match(/^(.*:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
  if (dotted) {
    const [p, q, r, t] = dotted.slice(2).map(Number);
    a = `${dotted[1]}${((p << 8) | q).toString(16)}:${((r << 8) | t).toString(16)}`;
  }
  const [left, right] = a.includes("::") ? a.split("::") : [a, null];
  const head = left ? left.split(":") : [];
  const tail = right ? right.split(":") : [];
  const fill = right === null ? [] : Array(8 - head.length - tail.length).fill("0");
  const h = [...head, ...fill, ...tail].map((x) => parseInt(x, 16));
  const zeros = (from, to) => h.slice(from, to).every((x) => x === 0);
  const mapped = zeros(0, 5) && h[5] === 0xffff;
  const compatible = zeros(0, 6) && (h[6] !== 0 || h[7] > 1);
  const nat64 = h[0] === 0x64 && h[1] === 0xff9b && (zeros(2, 6) || h[2] === 1);
  if (!mapped && !compatible && !nat64) return null;
  return [h[6] >> 8, h[6] & 255, h[7] >> 8, h[7] & 255].join(".");
}

export default async function execute(input, ctx) {
  const url = String(input.url || "").trim();
  if (!/^https?:\/\//i.test(url)) {
    const err = new Error("Webhook URL must start with http:// or https://");
    err.code = "invalid_input";
    throw err;
  }
  await assertPublicUrl(url, ["1", "true"].includes(String(ctx?.connections?.webhooks?.allowPrivate ?? "")));
  const deliveryId = `whd_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const event = String(input.event || "event");
  const rawBody = JSON.stringify({ id: deliveryId, event, data: input.payload ?? {} });
  const ts = Math.floor(Date.now() / 1000);
  // BLOK-174: an endpoint's own secret (stored by the app when the endpoint was registered) signs
  // its deliveries; the connection's `secret` is the fallback shared by every endpoint.
  const own = typeof input.secret === "string" && input.secret !== "" ? input.secret : null;
  const secret = own ?? ctx?.connections?.webhooks?.secret;
  if (!secret) {
    throw new Error("The webhooks connection has no `secret` field. Run: blokctl connection add webhooks --name webhooks --field secret=<signing secret>");
  }
  const sig = createHmac("sha256", secret).update(`${ts}.${rawBody}`).digest("hex");

  const res = await fetch(url, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-blok-delivery": deliveryId,
      "x-blok-event": event,
      "x-blok-signature": `t=${ts},v1=${sig}`,
    },
    body: rawBody,
    signal: AbortSignal.timeout(8000),
    redirect: "manual",
  });

  const db = await openDb(ctx);
  db.prepare(
    "INSERT INTO blok_webhook_deliveries (id, url, event, status, created_at) VALUES (?, ?, ?, ?, ?)",
  ).run(deliveryId, url, event, res.status, new Date().toISOString());
  return { deliveryId, status: res.status };
}
"#;

pub(crate) const TEAMS_CREATE_HANDLER: &str = r#"// Official @blok/teams multi-tenant workspace & RBAC creator (adapter: {{ADAPTER}}).
// Persists the team and binds `ownerId` with `owner` role atomically in SQLite.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);
let cachedDb;

async function openDb(ctx) {
  if (cachedDb) return cachedDb;
  const dbPath = ctx?.connections?.db?.path || resolve(PROJECT_ROOT, ".blok/blocks.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = typeof Bun !== "undefined"
    ? new (await import("bun:sqlite")).Database(dbPath, { create: true })
    : new (await import("node:sqlite")).DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS blok_teams (
      id TEXT PRIMARY KEY,
      slug TEXT NOT NULL UNIQUE,
      name TEXT NOT NULL,
      owner_id TEXT NOT NULL,
      created_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS blok_team_members (
      team_id TEXT NOT NULL,
      user_id TEXT NOT NULL,
      role TEXT NOT NULL,
      created_at TEXT NOT NULL,
      PRIMARY KEY(team_id, user_id)
    );
  `);
  cachedDb = db;
  return db;
}

export default async function execute(input, ctx) {
  const name = String(input.name || "").trim();
  if (!name) {
    const err = new Error("Team name is required.");
    err.code = "invalid_input";
    throw err;
  }
  const baseSlug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "team";
  const teamId = `team_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const slug = `${baseSlug}-${teamId.slice(-6)}`;
  const now = new Date().toISOString();
  const db = await openDb(ctx);
  db.prepare(
    "INSERT INTO blok_teams (id, slug, name, owner_id, created_at) VALUES (?, ?, ?, ?, ?)",
  ).run(teamId, slug, name, input.ownerId, now);
  db.prepare(
    "INSERT INTO blok_team_members (team_id, user_id, role, created_at) VALUES (?, ?, 'owner', ?)",
  ).run(teamId, input.ownerId, now);
  return { teamId, name };
}
"#;
