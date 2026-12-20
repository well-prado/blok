//! The `sql` adapter of the official blocks (ADR 0020): handlers keep their rows in the project
//! database through `ctx.sql` (the server's own `DATABASE_URL`, `.blok/dev.sqlite` in dev), so
//! replicas share them and a new container keeps them. No driver, no `db` connection: contracts
//! declare `effects: ["db"]`, which is what lends `ctx.sql` to the node.
//!
//! Tables use portable `TEXT`/`BIGINT` columns and `$1, $2, …` placeholders (SQLite and Postgres).
//! Each handler creates its tables once per worker. On Postgres the host runs `CREATE`/`ALTER`/`DROP`
//! under one advisory lock, so replicas creating the same table at once take turns.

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
  let a = address.toLowerCase();
  const mapped = a.match(/^::(?:ffff:)?(\d+\.\d+\.\d+\.\d+)$/);
  if (mapped) a = mapped[1];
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
  let a = address.toLowerCase();
  const mapped = a.match(/^::(?:ffff:)?(\d+\.\d+\.\d+\.\d+)$/);
  if (mapped) a = mapped[1];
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
