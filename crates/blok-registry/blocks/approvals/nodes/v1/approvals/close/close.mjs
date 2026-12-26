// Official @blok/approvals, settling (adapter: {{ADAPTER}}).
// The row is the truth, not the signal: an answer and the end of the time may come together, and
// the first UPDATE of an open row wins. A retried step finds the row already settled.
import { CHANNELS, approval, event, fail, links, outcome } from "../lib/lib.mjs";

const SETTLED = { expire: "expired", refuse: "refused", approve: "approved" };

async function handOver(row, input, ctx) {
  const { rows } = await ctx.sql(
    "SELECT * FROM blok_approval_approvers WHERE approval_id = $1 AND round = 2 ORDER BY approver_id", [row.id]);
  const people = rows.map((r) => ({ id: r.approver_id, name: r.name, ...Object.fromEntries(CHANNELS.map((c) => [c, r[c]])) }));
  const { statements, deliveries } = links(row.id, 2, people, input.channels);
  // Again after a crash: the row is in round 2 already, and only the links are new.
  if (row.round === 1) {
    row.expires_at_ms = ctx.now + Number(row.expires_in_ms);
    statements.unshift({
      sql: "UPDATE blok_approvals SET round = 2, expires_at_ms = $2, handed_by = $3 WHERE id = $1 AND status = 'open' AND round = 1",
      params: [row.id, row.expires_at_ms, ctx.stepKey],
      expect: { rows: 1 },
    }, event(ctx, row.id, "handed_over", { detail: people.map((p) => p.id).join(", ") }));
  }
  await ctx.sql(statements);
  return deliveries;
}

async function settle(row, ctx) {
  const status = SETTLED[row.on_expire] ?? "expired";
  await ctx.sql([
    { sql: "UPDATE blok_approvals SET status = $2, decided_at = $3, decided_via = 'time' WHERE id = $1 AND status = 'open'",
      params: [row.id, status, new Date(ctx.now).toISOString()], expect: { rows: 1 } },
    event(ctx, row.id, "expired", { detail: status }),
  ]);
}

export default async function execute(input, ctx) {
  let row = await approval(ctx, input.id);
  if (!row) fail("not_found", `No question "${input.id}".`);
  let deliveries = [];
  let handedOver = false;
  if (row.status === "open") {
    if (!input.timedOut) fail("still_open", "Nobody answered yet: the signal did not come from an answer.");
    // This step handed the question over before it crashed: the new people were not told yet.
    const again = row.handed_by !== null && row.handed_by === ctx.stepKey;
    handedOver = row.on_expire === "reassign" && (Number(row.round) === 1 || again);
    try {
      if (handedOver) deliveries = await handOver({ ...row, round: Number(row.round) }, input, ctx);
      else await settle(row, ctx);
    } catch (err) {
      if (err.code !== "sql_expect_failed") throw err;
      handedOver = false; // An answer came first.
    }
    row = await approval(ctx, input.id);
  }
  const left = Math.max(Number(row.expires_at_ms) - ctx.now, 1);
  return {
    ...outcome(row),
    handedOver,
    wait: `${left}ms`,
    expiresAt: new Date(Number(row.expires_at_ms)).toISOString(),
    deliveries,
  };
}
