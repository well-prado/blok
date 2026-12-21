// Official @blok/notifications delivery recorder (adapter: {{ADAPTER}}).
// The step after the app's send step in workflows/notifications/deliver-<channel>@1: moves a
// `pending` (or earlier `failed`) delivery to `sent` or `failed`, with the provider's message id
// or the error, counting attempts. Recording `sent` again answers the same row (a retried step);
// a channel that was never handed on (delivered, opted_out, no_address, not_requested) or is
// already sent cannot change.
function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  throw err;
}

const shape = (row) => ({
  deliveryId: row.id,
  notificationId: row.notification_id,
  channel: row.channel,
  status: row.status,
  attempts: Number(row.attempts),
});

export default async function execute(input, ctx) {
  const id = String(input.deliveryId);
  const [update, read] = await ctx.sql([
    {
      sql: `UPDATE blok_notification_deliveries
               SET status = $2, provider_id = COALESCE($3, provider_id), error = $4, attempts = attempts + 1, updated_at = $5
             WHERE id = $1 AND status IN ('pending', 'failed')`,
      params: [id, input.status, input.providerId ?? null, input.status === "failed" ? (input.error ?? null) : null, new Date(ctx.now ?? Date.now()).toISOString()],
    },
    { sql: "SELECT id, notification_id, channel, status, attempts FROM blok_notification_deliveries WHERE id = $1", params: [id] },
  ]);
  const row = read.rows[0];
  if (!row) fail("not_found", `No delivery ${id}.`);
  if (Number(update.rowsAffected ?? 0) === 0 && !(row.status === "sent" && input.status === "sent")) {
    fail("not_pending", `Delivery ${id} is ${row.status}: only a pending or failed delivery is recorded.`);
  }
  return shape(row);
}
