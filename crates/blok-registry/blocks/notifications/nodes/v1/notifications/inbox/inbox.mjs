// Official @blok/notifications inbox (adapter: {{ADAPTER}}).
// Pages the in-app notifications of one user (`ctx.sql`), newest first, and first marks read the
// ones named in `read` (or all of them with `readAll`), only ever that user's own. `after` is the
// id of the last notification of the previous page; `unread` counts what is still unread.
function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  throw err;
}

async function markRead(ctx, userId, input) {
  const ids = [...new Set(input.read ?? [])];
  if (input.readAll !== true && ids.length === 0) return 0;
  const only = input.readAll === true ? "" : ` AND id IN (${ids.map((_, i) => `$${i + 3}`).join(", ")})`;
  const { rowsAffected } = await ctx.sql(
    `UPDATE blok_notification_messages SET read_at = $2
      WHERE user_id = $1 AND in_app = 1 AND read_at IS NULL${only}`,
    [userId, new Date(ctx.now ?? Date.now()).toISOString(), ...(input.readAll === true ? [] : ids)],
  );
  return Number(rowsAffected ?? 0);
}

async function cursorOf(ctx, userId, after) {
  if (after == null) return null;
  const { rows } = await ctx.sql(
    "SELECT created_at, id FROM blok_notification_messages WHERE id = $1 AND user_id = $2 AND in_app = 1",
    [String(after), userId],
  );
  if (rows.length === 0) fail("invalid_input", "after is not the id of one of this user's notifications.");
  return rows[0];
}

export default async function execute(input, ctx) {
  const userId = String(input.userId);
  if (userId.trim() === "" || userId === "*") fail("invalid_input", 'userId names one user: not blank, not "*".');
  const marked = await markRead(ctx, userId, input);
  const cursor = await cursorOf(ctx, userId, input.after);
  const limit = input.limit ?? 20;
  const { rows } = await ctx.sql(
    `SELECT id, type, title, body, data_json, read_at, created_at FROM blok_notification_messages
      WHERE user_id = $1 AND in_app = 1 AND ($2 = 0 OR read_at IS NULL)
        AND ($3 IS NULL OR created_at < $3 OR (created_at = $3 AND id < $4))
      ORDER BY created_at DESC, id DESC LIMIT $5`,
    [userId, input.unreadOnly === true ? 1 : 0, cursor?.created_at ?? null, cursor?.id ?? "", limit + 1],
  );
  const { rows: count } = await ctx.sql(
    "SELECT COUNT(*) AS n FROM blok_notification_messages WHERE user_id = $1 AND in_app = 1 AND read_at IS NULL",
    [userId],
  );
  const page = rows.slice(0, limit);
  return {
    notifications: page.map((r) => ({
      id: r.id,
      type: r.type,
      title: r.title,
      body: r.body,
      data: JSON.parse(r.data_json),
      readAt: r.read_at ?? null,
      createdAt: r.created_at,
    })),
    next: rows.length > limit ? page[page.length - 1].id : null,
    unread: Number(count[0]?.n ?? 0),
    marked,
  };
}
