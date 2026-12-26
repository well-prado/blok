// Shared by the nodes of @blok/approvals: reading a question, making its links, keeping the trail.
import { createHash, randomBytes, randomUUID } from "node:crypto";

/** Where a person can be asked, in the order their channels are listed. */
export const CHANNELS = ["email", "slack", "telegram", "whatsapp"];
export const FIELD_TYPES = ["text", "textarea", "email", "number", "date", "select", "checkbox"];
const UNITS = { ms: 1, s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 };
/** A year: a question nobody answers for longer is a forgotten one. */
const MAX_WAIT_MS = 366 * UNITS.d;

export function fail(code, message, details) {
  throw Object.assign(new Error(message), { code, ...(details ? { details } : {}) });
}

/** `"3d"` in ms; `what` names the input in the message. */
export function durationMs(text, what) {
  const match = /^\s*(\d+)\s*(ms|s|m|h|d)\s*$/.exec(String(text));
  const ms = match ? Number(match[1]) * UNITS[match[2]] : 0;
  if (ms < 1 || ms > MAX_WAIT_MS) fail("invalid_input", `${what} is a time such as "3d", "4h" or "30m", up to a year.`);
  return ms;
}

export const sha256 = (text) => createHash("sha256").update(String(text)).digest("hex");
export const iso = (ctx) => new Date(ctx.now).toISOString();
export const newId = () => `apr_${randomBytes(12).toString("hex")}`;

/** One line of the trail. `id` makes a repeated step write it once. */
export function event(ctx, approvalId, kind, { who = null, via = null, detail = null, id = randomUUID() } = {}) {
  return {
    sql: `INSERT INTO blok_approval_events (id, approval_id, at, kind, who, via, detail)
          VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (id) DO NOTHING`,
    params: [id, approvalId, iso(ctx), kind, who, via, detail],
  };
}

export async function approval(ctx, id) {
  const { rows } = await ctx.sql("SELECT * FROM blok_approvals WHERE id = $1", [String(id)]);
  return rows[0] ?? null;
}

/**
 * An address the way it is compared. WhatsApp calls people by digits alone, and still knows many Brazilian
 * mobiles without the 9 they gained later: both forms are one person.
 */
export function known(channel, address) {
  if (address == null || channel !== "whatsapp") return address ?? null;
  return address.replace(/\D/g, "").replace(/^(55\d{2})9(\d{8})$/, "$1$2");
}

/** Gives each approver of a round a new link and answers whom to tell, and where. */
export function links(approvalId, round, approvers, channels) {
  const statements = [];
  const deliveries = [];
  for (const person of approvers) {
    const token = randomBytes(24).toString("base64url");
    statements.push({
      sql: `INSERT INTO blok_approval_approvers
              (approval_id, round, approver_id, name, email, slack, telegram, whatsapp, token_hash)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (approval_id, round, approver_id) DO UPDATE SET token_hash = excluded.token_hash`,
      params: [approvalId, round, person.id, person.name ?? null, ...CHANNELS.map((c) => person[c] ?? null), sha256(token)],
    });
    for (const channel of CHANNELS) {
      if (person[channel] && (!channels || channels.includes(channel))) {
        deliveries.push({ approverId: person.id, name: person.name ?? person.id, channel, to: person[channel], token });
      }
    }
  }
  return { statements, deliveries };
}

/** The question as its run and its page read it. */
export function outcome(row) {
  const answered = row.answer_json === null ? null : JSON.parse(row.answer_json);
  return {
    id: row.id,
    outcome: row.status,
    approved: row.status === "approved",
    by: row.decided_by,
    byName: row.decided_by === null ? null : (row.decided_name ?? row.decided_by),
    via: row.decided_via,
    at: row.decided_at,
    comment: row.comment,
    answer: answered,
  };
}
