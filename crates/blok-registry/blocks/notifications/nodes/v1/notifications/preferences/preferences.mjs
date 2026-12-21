// Official @blok/notifications preferences (adapter: {{ADAPTER}}).
// Reads, and when `set` is given first writes, the notification preferences of one user, or the
// app's defaults when userId is null (stored under user "*"). A choice is per type ("*": every
// type) and channel; `enabled: null` removes it, so the next level decides again. The answer lists
// the choices stored for that scope and, for every type asked or chosen, what each channel
// resolves to and which level decided it (notifications/lib@1, as notifications/send@1 resolves).
import { ANY, CHANNELS, fail, preferenceRows, resolve } from "../lib/lib.mjs";

function scopeOf(input) {
  if (input.userId == null) return null;
  const userId = String(input.userId);
  if (userId.trim() === "" || userId === ANY) fail("invalid_input", 'userId names one user (null for the app\'s defaults): not blank, not "*".');
  return userId;
}

function changesOf(input) {
  return (input.set ?? []).map((change, i) => {
    const type = String(change.type ?? "").trim();
    if (type === "") fail("invalid_input", `set[${i}].type is a notification type or "*".`);
    if (!CHANNELS.includes(change.channel)) fail("invalid_input", `set[${i}].channel is one of ${CHANNELS.join(", ")}.`);
    return { type, channel: change.channel, enabled: change.enabled ?? null };
  });
}

function write(scope, changes, now) {
  return changes.map(({ type, channel, enabled }) =>
    enabled === null
      ? { sql: "DELETE FROM blok_notification_preferences WHERE user_id = $1 AND type = $2 AND channel = $3", params: [scope, type, channel] }
      : {
        sql: `INSERT INTO blok_notification_preferences (user_id, type, channel, enabled, updated_at) VALUES ($1, $2, $3, $4, $5)
              ON CONFLICT (user_id, type, channel) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at`,
        params: [scope, type, channel, enabled ? 1 : 0, now],
        expect: { rows: 1 },
      });
}

export default async function execute(input, ctx) {
  const userId = scopeOf(input);
  const scope = userId ?? ANY;
  const changes = changesOf(input);
  if (changes.length > 0) await ctx.sql(write(scope, changes, new Date(ctx.now ?? Date.now()).toISOString()));
  const { rows: own } = await ctx.sql(
    "SELECT type, channel, enabled, updated_at FROM blok_notification_preferences WHERE user_id = $1 ORDER BY type, channel",
    [scope],
  );
  const asked = (input.types ?? []).map((t) => String(t).trim()).filter((t) => t !== "");
  const types = [...new Set([ANY, ...[...asked, ...own.map((r) => r.type)].sort()])];
  const rows = await preferenceRows(ctx, userId, types);
  return {
    userId,
    choices: own.map((r) => ({ type: r.type, channel: r.channel, enabled: Number(r.enabled) === 1, updatedAt: r.updated_at })),
    effective: types.flatMap((type) => CHANNELS.map((channel) => ({ type, channel, ...resolve(rows, userId, type, channel) }))),
  };
}
