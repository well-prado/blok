// Official @blok/auth session opener (adapter: {{ADAPTER}}).
// Opens a session for a user the workflow has ALREADY verified: the same 15-minute access token
// and single-use refresh token as auth/verify-credentials@1, in this adapter's own SQLite file
// (`.blok/blocks.sqlite`). It never decides whether the caller may sign in; the step before it
// does. A user it makes has no password (password_hash "!", which no password verifies).
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  ACCESS_TTL_SECONDS, NO_PASSWORD, SESSION_TTL_SECONDS, accessToken, fail, newId, newSecret, normalizeEmail, nowMs, nowSeconds, sha256,
} from "../lib/lib.mjs";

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

function findOrCreate(db, input, ctx) {
  const userId = input.userId == null ? null : String(input.userId);
  const email = input.email == null ? null : normalizeEmail(input.email);
  if (input.email != null && !email) fail("invalid_input", "email is not an e-mail address.");
  if (userId === "" || (userId === null && !email)) fail("invalid_input", "Give the userId or the email of the verified user.");
  const byId = db.prepare("SELECT id, email FROM blok_auth_users WHERE id = ?");
  const byEmail = db.prepare("SELECT id, email FROM blok_auth_users WHERE email = ?");
  let user = userId !== null ? byId.get(userId) : byEmail.get(email);
  if (user && userId !== null && email && user.email !== email) fail("unknown_user", "No user has this id and e-mail.");
  if (!user && userId === null && input.createIfMissing === true) {
    db.prepare(
      "INSERT OR IGNORE INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES (?, ?, ?, ?, ?)",
    ).run(newId("usr_"), email, NO_PASSWORD, "{{ADAPTER}}", new Date(nowMs(ctx)).toISOString());
    user = byEmail.get(email);
  }
  if (!user) fail("unknown_user", "No such user.");
  return user;
}

export default async function execute(input, ctx) {
  const db = await openDb(ctx);
  const user = findOrCreate(db, input, ctx);
  const now = nowSeconds(ctx);
  const refreshToken = newSecret("rt_");
  db.prepare(
    "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
  ).run(sha256(refreshToken), randomUUID(), user.id, now + SESSION_TTL_SECONDS, now);
  return { userId: user.id, token: accessToken(ctx, user, now), expiresIn: ACCESS_TTL_SECONDS, refreshToken };
}
