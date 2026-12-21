// Shared code of @blok/notifications (module notifications/lib@1): the channels, the block's own
// defaults and how a user's preferences resolve. Used by notifications/send@1 and
// notifications/preferences@1, so both answer the same thing for one user.

/** Every channel the block knows, in the order outcomes are reported. */
export const CHANNELS = ["in_app", "email", "sms", "push", "chat"];

/** The block's own defaults, when neither the user nor the app chose: in-app and e-mail on. */
export const BUILTIN = { in_app: true, email: true, sms: false, push: false, chat: false };

/** The `user_id` and `type` that mean "every user" (the app's defaults) and "every type". */
export const ANY = "*";

export function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  throw err;
}

/** The preference rows that can decide `types` for `userId` (null: the app's defaults only). */
export async function preferenceRows(ctx, userId, types) {
  const scopes = userId === null ? [ANY] : [userId, ANY];
  const kinds = [...new Set([ANY, ...types])];
  const { rows } = await ctx.sql(
    `SELECT user_id, type, channel, enabled, updated_at FROM blok_notification_preferences
      WHERE user_id IN (${scopes.map((_, i) => `$${i + 1}`).join(", ")})
        AND type IN (${kinds.map((_, i) => `$${scopes.length + i + 1}`).join(", ")})`,
    [...scopes, ...kinds],
  );
  return rows;
}

/**
 * Whether `channel` is on for notifications of `type`, and which choice decided it:
 * "user" (the user's own row for this type or for every type), "default" (the app's) or "builtin".
 */
export function resolve(rows, userId, type, channel) {
  const order = [
    [userId, type, "user"],
    [userId, ANY, "user"],
    [ANY, type, "default"],
    [ANY, ANY, "default"],
  ];
  for (const [who, kind, source] of order) {
    if (who === null) continue;
    const row = rows.find((r) => r.user_id === who && r.type === kind && r.channel === channel);
    if (row) return { enabled: Number(row.enabled) === 1, source };
  }
  return { enabled: BUILTIN[channel], source: "builtin" };
}
