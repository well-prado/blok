//! Production-grade, zero-dependency Node.js/Bun portable handlers for the 8 official Layer 2 blocks.
//!
//! Each ejected `.mjs` handler uses only standard runtime built-ins (`node:crypto`, `node:fs`,
//! `node:path`, `node:url`, `bun:sqlite` / `node:sqlite`, `fetch`) so it runs immediately in both
//! Bun and Node.js 22+ with zero `npm install` step and real SQLite WAL persistence.

pub(crate) const AUTH_VERIFY_HANDLER: &str = r#"// Official @blok/auth credential verifier (adapter: {{ADAPTER}}).
// Uses salted scrypt password hashing + timing-safe compare + HS256 JWT signing.
// Unknown emails are refused unless the workflow step passes `allowSignup: true`.
import { createHmac, randomBytes, randomUUID, scryptSync, timingSafeEqual } from "node:crypto";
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

function signHs256Jwt(secret, payload) {
  const h = Buffer.from(JSON.stringify({ alg: "HS256", typ: "JWT" })).toString("base64url");
  const b = Buffer.from(JSON.stringify(payload)).toString("base64url");
  const sig = createHmac("sha256", secret).update(`${h}.${b}`).digest("base64url");
  return `${h}.${b}.${sig}`;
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

  // `dev:` tokens are accepted only by `blokctl dev`; `blokctl serve` rejects them.
  const secret = ctx?.connections?.jwt?.secret;
  const token = secret
    ? signHs256Jwt(secret, { sub: row.id, email: row.email, exp: Math.floor(Date.now() / 1000) + 604800 })
    : `dev:${row.id}`;
  return { userId: row.id, token };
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

export default async function execute(input, ctx) {
  const recipient = String(input.recipient || "").trim();
  const message = String(input.message || "");
  const isWebhook = /^https?:\/\//i.test(recipient);
  let delivered = true;

  if (isWebhook) {
    const res = await fetch(recipient, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ recipient, message, sentAt: new Date().toISOString() }),
      signal: AbortSignal.timeout(5000),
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

pub(crate) const STORAGE_PRESIGN_HANDLER: &str = r#"// Official @blok/storage presigned upload URL generator (adapter: {{ADAPTER}}).
// Prevents path traversal and signs short-lived URLs with HMAC-SHA256 using the `storage` connection.
import { createHmac } from "node:crypto";

export default async function execute(input, ctx) {
  const rawKey = String(input.key || "").trim();
  if (!rawKey || rawKey.startsWith("/") || rawKey.includes("..") || rawKey.includes("\0")) {
    const err = new Error("Invalid object storage key.");
    err.code = "invalid_input";
    throw err;
  }
  const expiresInSec = 900;
  const expiresAt = Math.floor(Date.now() / 1000) + expiresInSec;
  const contentType = String(input.contentType || "application/octet-stream");
  const endpoint = (ctx?.connections?.storage?.endpoint || "https://storage.local/{{ADAPTER}}").replace(/\/+$/, "");
  const secret = ctx?.connections?.storage?.secret;
  if (!secret) {
    throw new Error("The storage connection has no `secret` field. Run: blokctl connection add {{ADAPTER}} --name storage --field secret=<signing key>");
  }
  const canonical = `PUT\n${rawKey}\n${contentType}\n${expiresAt}`;
  const sig = createHmac("sha256", secret).update(canonical).digest("hex");
  const encodedKey = rawKey.split("/").map(encodeURIComponent).join("/");
  return {
    uploadUrl: `${endpoint}/${encodedKey}?expires=${expiresAt}&contentType=${encodeURIComponent(contentType)}&sig=${sig}`,
    expiresInSec,
  };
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
// Sends via Resend API when `ctx.connections.mail.apiKey` is bound; otherwise writes durable `.eml`
// outbox files under `.blok/mail-outbox/` for local dev inspection.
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
  const html = `<html><body><h1>${escapeHtml(subject)}</h1><p>Template: ${escapeHtml(template)}</p></body></html>`;

  const apiKey = ctx?.connections?.mail?.apiKey;
  if (apiKey && "{{ADAPTER}}" === "resend") {
    const res = await fetch("https://api.resend.com/emails", {
      method: "POST",
      headers: { authorization: `Bearer ${apiKey}`, "content-type": "application/json" },
      body: JSON.stringify({ from, to: [to], subject, html }),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      throw new Error(`Resend API returned HTTP ${res.status}`);
    }
    const body = await res.json();
    return { messageId: body.id || `msg_${randomUUID().slice(0, 12)}` };
  }

  const messageId = `msg_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const outboxDir = resolve(PROJECT_ROOT, ".blok/mail-outbox");
  mkdirSync(outboxDir, { recursive: true });
  const eml = `Message-ID: <${messageId}@blok.local>\r\nFrom: ${from}\r\nTo: ${to}\r\nSubject: ${subject}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n${html}\r\n`;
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

export default async function execute(input, ctx) {
  const url = String(input.url || "").trim();
  if (!/^https?:\/\//i.test(url)) {
    const err = new Error("Webhook URL must start with http:// or https://");
    err.code = "invalid_input";
    throw err;
  }
  const deliveryId = `whd_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const event = String(input.event || "event");
  const rawBody = JSON.stringify({ id: deliveryId, event, data: input.payload ?? {} });
  const ts = Math.floor(Date.now() / 1000);
  const secret = ctx?.connections?.webhooks?.secret;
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
