// Official @blok/notifications sender (adapter: {{ADAPTER}}).
// Decides, for one notification, every channel by the user's preferences (notifications/lib@1),
// records the notification and one delivery row per channel in one transaction (`ctx.sql`), and
// answers each channel's outcome. In-app is delivered here (the inbox reads these rows); every
// other accepted channel is left `pending` for the workflow's deliver-<channel> step, which sends
// it with the provider the app wires. The same idempotency key (by default `ctx.stepKey`, so a
// retried or replayed step) answers the first notification and records nothing more.
import { randomUUID } from "node:crypto";
import { ANY, CHANNELS, fail, preferenceRows, resolve } from "../lib/lib.mjs";

/** The field of `to` that holds a channel's address. */
const ADDRESS = { email: "email", sms: "phone", push: "push", chat: "chat" };

function request(input, ctx) {
  const userId = String(input.userId ?? "");
  const type = String(input.type ?? "").trim();
  if (userId.trim() === "" || userId === ANY) fail("invalid_input", 'userId names one user: not blank, not "*".');
  if (type === "" || type === ANY) fail("invalid_input", 'type names one kind of notification: not blank, not "*".');
  const wanted = input.channels ?? CHANNELS;
  const unknown = wanted.find((c) => !CHANNELS.includes(c));
  if (unknown !== undefined) fail("invalid_input", `Unknown channel "${unknown}": one of ${CHANNELS.join(", ")}.`);
  const key = input.idempotencyKey ?? ctx?.stepKey ?? null;
  return {
    userId,
    type,
    wanted,
    key: key === null ? null : String(key),
    title: String(input.title),
    body: String(input.body ?? ""),
    data: input.data ?? {},
    to: input.to ?? {},
  };
}

/** What happens on `channel`: its status and, when it is sent elsewhere, the address. */
function decide(req, rows, channel) {
  if (!req.wanted.includes(channel)) return { status: "not_requested", address: null };
  if (!resolve(rows, req.userId, req.type, channel).enabled) return { status: "opted_out", address: null };
  if (channel === "in_app") return { status: "delivered", address: null };
  const raw = req.to[ADDRESS[channel]];
  const address = typeof raw === "string" && raw.trim() !== "" ? raw.trim() : null;
  return address === null ? { status: "no_address", address } : { status: "pending", address };
}

async function replay(ctx, key) {
  const { rows } = await ctx.sql(
    `SELECT m.id AS notification_id, d.id, d.channel, d.status, d.address
       FROM blok_notification_messages m JOIN blok_notification_deliveries d ON d.notification_id = m.id
      WHERE m.idempotency_key = $1`,
    [key],
  );
  if (rows.length === 0) return null;
  // send@1 writes a row for every channel in the notification's own transaction.
  const channels = {};
  for (const row of rows) {
    channels[row.channel] = { status: row.status, deliveryId: row.id, address: row.address ?? null };
  }
  return { notificationId: rows[0].notification_id, replayed: true, channels };
}

function statements(req, id, channels, now) {
  const message = {
    sql: `INSERT INTO blok_notification_messages (id, user_id, type, title, body, data_json, in_app, idempotency_key, created_at)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)`,
    params: [id, req.userId, req.type, req.title, req.body, JSON.stringify(req.data),
      channels.in_app.status === "delivered" ? 1 : 0, req.key, now],
    expect: { rows: 1 },
  };
  const deliveries = CHANNELS.map((channel) => ({
    sql: `INSERT INTO blok_notification_deliveries (id, notification_id, channel, status, address, created_at, updated_at)
          VALUES ($1, $2, $3, $4, $5, $6, $6)`,
    params: [channels[channel].deliveryId, id, channel, channels[channel].status, channels[channel].address, now],
    expect: { rows: 1 },
  }));
  return [message, ...deliveries];
}

export default async function execute(input, ctx) {
  const req = request(input, ctx);
  if (req.key !== null) {
    const earlier = await replay(ctx, req.key);
    if (earlier) return earlier;
  }
  const rows = await preferenceRows(ctx, req.userId, [req.type]);
  const id = `ntf_${randomUUID()}`;
  const channels = {};
  for (const channel of CHANNELS) {
    channels[channel] = { ...decide(req, rows, channel), deliveryId: `ndl_${randomUUID()}` };
  }
  try {
    await ctx.sql(statements(req, id, channels, new Date(ctx.now ?? Date.now()).toISOString()));
  } catch (err) {
    // Another call with this key won the race: answer its notification.
    const earlier = req.key === null ? null : await replay(ctx, req.key);
    if (earlier) return earlier;
    throw err;
  }
  return { notificationId: id, replayed: false, channels };
}
