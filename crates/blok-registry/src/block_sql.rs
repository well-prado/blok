//! The `sql` adapter of the official blocks (ADR 0020): handlers keep their rows in the project
//! database through `ctx.sql` (the server's own `DATABASE_URL`, `.blok/dev.sqlite` in dev), so
//! replicas share them and a new container keeps them. No driver, no `db` connection: contracts
//! declare `effects: ["db"]`, which is what lends `ctx.sql` to the node.
//!
//! Tables use portable `TEXT`/`BIGINT` columns and `$1, $2, …` placeholders (SQLite and Postgres).
//! Each handler creates its tables once per worker. On Postgres the host runs `CREATE`/`ALTER`/`DROP`
//! under one advisory lock, so replicas creating the same table at once take turns.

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

pub(crate) const BILLING_INVOICE_HANDLER: &str = r#"// Official @blok/billing durable invoice recorder (adapter: {{ADAPTER}}).
// Invoices live in the project database (`ctx.sql`), shared by every replica of the server.
import { randomUUID } from "node:crypto";

const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_invoices (
      id TEXT PRIMARY KEY,
      amount_cents BIGINT NOT NULL,
      currency TEXT NOT NULL,
      status TEXT NOT NULL,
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
  const amount = Number(input.amount);
  if (!Number.isInteger(amount) || amount <= 0) {
    const err = new Error("Invoice amount must be a positive integer (in minor currency units).");
    err.code = "invalid_input";
    throw err;
  }
  const currency = String(input.currency || "USD").trim().toUpperCase().slice(0, 3);
  const invoiceId = `inv_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  await ensureSchema(ctx);
  await ctx.sql(
    "INSERT INTO blok_invoices (id, amount_cents, currency, status, adapter, created_at) VALUES ($1, $2, $3, 'recorded', $4, $5)",
    [invoiceId, amount, currency, "{{ADAPTER}}", new Date().toISOString()],
  );
  return { invoiceId };
}
"#;

pub(crate) const NOTIF_DISPATCH_HANDLER: &str = r#"// Official @blok/notifications dispatcher (adapter: {{ADAPTER}}).
// Records every alert in the project database (`ctx.sql`) and POSTs it when the recipient is a URL.
import { randomUUID } from "node:crypto";
import { lookup } from "node:dns/promises";
import { isIP } from "node:net";

const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_notifications (
      id TEXT PRIMARY KEY,
      recipient TEXT NOT NULL,
      message TEXT NOT NULL,
      channel TEXT NOT NULL,
      delivered BIGINT NOT NULL,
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

  await ensureSchema(ctx);
  await ctx.sql(
    "INSERT INTO blok_notifications (id, recipient, message, channel, delivered, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
    [randomUUID(), recipient, message, isWebhook ? "webhook" : "{{ADAPTER}}", delivered ? 1 : 0, new Date().toISOString()],
  );
  return { delivered };
}
"#;

pub(crate) const QUEUE_ENQUEUE_HANDLER: &str = r#"// Official @blok/queue durable job producer (adapter: {{ADAPTER}}).
// Inserts the job into the server's own `blok_dispatch` table (`ctx.sql`), so `blokctl serve
// --workers` on any replica claims and runs it with retries and concurrency leases.
import { randomUUID } from "node:crypto";

export default async function execute(input, ctx) {
  const queue = String(input.queue || "").trim();
  if (!queue) {
    const err = new Error("Queue name is required.");
    err.code = "invalid_input";
    throw err;
  }
  const jobId = `job_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  await ctx.sql(
    "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES ($1, $2, $3, 'pending', NULL, NULL, 0, $4)",
    [jobId, queue, JSON.stringify(input.payload ?? {}), Date.now()],
  );
  return { jobId };
}
"#;

pub(crate) const WEBHOOK_DELIVER_HANDLER: &str = r#"// Official @blok/webhooks HMAC-SHA256 outbound delivery handler (adapter: {{ADAPTER}}).
// Signs the payload with `X-Blok-Signature: t=<ts>,v1=<hex>` using the `webhooks` connection secret,
// POSTs via fetch, and audits the delivery in the project database (`ctx.sql`).
import { createHmac, randomUUID } from "node:crypto";
import { lookup } from "node:dns/promises";
import { isIP } from "node:net";

const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_webhook_deliveries (
      id TEXT PRIMARY KEY,
      url TEXT NOT NULL,
      event TEXT NOT NULL,
      status BIGINT NOT NULL,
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
    redirect: "manual",
  });

  await ensureSchema(ctx);
  await ctx.sql(
    "INSERT INTO blok_webhook_deliveries (id, url, event, status, created_at) VALUES ($1, $2, $3, $4, $5)",
    [deliveryId, url, event, res.status, new Date().toISOString()],
  );
  return { deliveryId, status: res.status };
}
"#;

pub(crate) const TEAMS_CREATE_HANDLER: &str = r#"// Official @blok/teams multi-tenant workspace & RBAC creator (adapter: {{ADAPTER}}).
// Persists the team and binds `ownerId` with the `owner` role in one transaction of the project
// database (`ctx.sql`), shared by every replica of the server.
import { randomUUID } from "node:crypto";

const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_teams (
      id TEXT PRIMARY KEY,
      slug TEXT NOT NULL UNIQUE,
      name TEXT NOT NULL,
      owner_id TEXT NOT NULL,
      created_at TEXT NOT NULL
    )`,
  },
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_team_members (
      team_id TEXT NOT NULL,
      user_id TEXT NOT NULL,
      role TEXT NOT NULL,
      created_at TEXT NOT NULL,
      PRIMARY KEY (team_id, user_id)
    )`,
  },
];
let schemaReady;

// Once per worker; replicas creating the tables at once take turns on the host.
function ensureSchema(ctx) {
  schemaReady ??= ctx.sql(SCHEMA).catch((err) => {
    schemaReady = undefined;
    throw err;
  });
  return schemaReady;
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
  await ensureSchema(ctx);
  await ctx.sql([
    {
      sql: "INSERT INTO blok_teams (id, slug, name, owner_id, created_at) VALUES ($1, $2, $3, $4, $5)",
      params: [teamId, slug, name, input.ownerId, now],
    },
    {
      sql: "INSERT INTO blok_team_members (team_id, user_id, role, created_at) VALUES ($1, $2, 'owner', $3)",
      params: [teamId, input.ownerId, now],
    },
  ]);
  return { teamId, name };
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

pub(crate) const BILLING_INVOICE_CONTRACT: &str = r#"{
  "id": "billing/record-invoice@1",
  "description": "Persists an invoice in the project database ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "amount": { "type": "integer" }, "currency": { "type": "string" } },
    "required": ["amount"]
  },
  "output": {
    "type": "object",
    "properties": { "invoiceId": { "type": "string" } },
    "required": ["invoiceId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"]
}
"#;

pub(crate) const BILLING_CHECKOUT_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "BillingCheckout",
  "description": "Records an invoice using the {{ADAPTER}} billing block.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/billing/checkout",
      "status": 201,
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "invoice",
      "node": "billing/record-invoice@1",
      "inputs": { "amount": "${request.body.amount}", "currency": "USD" }
    }
  ]
}
"#;

pub(crate) const NOTIF_DISPATCH_CONTRACT: &str = r#"{
  "id": "notifications/dispatch@1",
  "description": "Dispatches a multi-channel notification and records it in the project database ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "recipient": { "type": "string" }, "message": { "type": "string" } },
    "required": ["recipient", "message"]
  },
  "output": {
    "type": "object",
    "properties": { "delivered": { "type": "boolean" } },
    "required": ["delivered"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["network", "db"]
}
"#;

pub(crate) const NOTIF_SEND_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "NotificationsSend",
  "description": "Sends a notification ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/notifications/send", "status": 202, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
  "steps": [
    {
      "name": "send",
      "node": "notifications/dispatch@1",
      "inputs": { "recipient": "${request.body.recipient}", "message": "${request.body.message}" }
    }
  ]
}
"#;

pub(crate) const QUEUE_ENQUEUE_CONTRACT: &str = r#"{
  "id": "queue/enqueue-job@1",
  "description": "Enqueues a durable background job in the server's dispatch table ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "queue": { "type": "string" }, "payload": {} },
    "required": ["queue", "payload"]
  },
  "output": {
    "type": "object",
    "properties": { "jobId": { "type": "string" } },
    "required": ["jobId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"]
}
"#;

pub(crate) const QUEUE_ENQUEUE_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "QueueEnqueue",
  "description": "Pushes a background job to a named queue ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/queues/:queue/jobs",
      "status": 202,
      "auth": { "mode": "required", "roles": ["admin"] },
      "idempotency": { "required": true },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "job",
      "node": "queue/enqueue-job@1",
      "inputs": { "queue": "${request.params.queue}", "payload": "${request.body}" }
    }
  ]
}
"#;

pub(crate) const WEBHOOK_DELIVER_CONTRACT: &str = r#"{
  "id": "webhooks/deliver@1",
  "description": "Signs and delivers an outbound webhook event, audited in the project database ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "url": { "type": "string" }, "event": { "type": "string" }, "payload": {} },
    "required": ["url", "event", "payload"]
  },
  "output": {
    "type": "object",
    "properties": { "deliveryId": { "type": "string" }, "status": { "type": "integer" } },
    "required": ["deliveryId", "status"],
    "additionalProperties": false
  },
  "idempotent": true,
  "retries": 3,
  "errors": ["invalid_input"],
  "effects": ["network", "db"],
  "connections": {
    "webhooks": { "provider": "webhooks" }
  }
}
"#;

pub(crate) const WEBHOOK_DELIVER_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "WebhooksDeliver",
  "description": "Delivers a signed outbound webhook ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/webhooks/deliver", "status": 200, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
  "steps": [
    {
      "name": "deliver",
      "node": "webhooks/deliver@1",
      "inputs": {
        "url": "${request.body.url}",
        "event": "${request.body.event}",
        "payload": "${request.body.payload}"
      },
      "connect": { "webhooks": "webhooks" }
    }
  ]
}
"#;

pub(crate) const TEAMS_CREATE_CONTRACT: &str = r#"{
  "id": "teams/create@1",
  "description": "Creates a tenant-scoped team owned by the authenticated principal, in the project database ({{ADAPTER}} adapter).",
  "input": {
    "type": "object",
    "properties": { "ownerId": { "type": "string" }, "name": { "type": "string", "pattern": "\\S" } },
    "required": ["ownerId", "name"]
  },
  "output": {
    "type": "object",
    "properties": { "teamId": { "type": "string" }, "name": { "type": "string" } },
    "required": ["teamId", "name"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"]
}
"#;

pub(crate) const TEAMS_CREATE_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "TeamsCreate",
  "description": "Creates a team for the authenticated user ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/teams",
      "status": 201,
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "team",
      "node": "teams/create@1",
      "inputs": { "ownerId": "${auth.subject}", "name": "${request.body.name}" }
    }
  ]
}
"#;
