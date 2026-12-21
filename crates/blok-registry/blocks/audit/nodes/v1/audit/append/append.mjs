// audit/append@1 (@blok/audit, ADR 0044): appends one event to a stream of the audit trail.
// It reads the stream's head, links the new event to it (hash chain, lib/audit/chain.mjs) and inserts
// it only while that head is still the head: the insert is guarded by the head's seq (expect 1 row)
// and by the unique (stream, seq), so two appends racing for one seq never both land; the loser fails
// with the retryable append_conflict and a durable run appends it again on the new head. The same
// step (ctx.stepKey) appends once: a retry after a commit answers the event it already wrote.
import { randomUUID } from "node:crypto";
import { GENESIS, canonicalJson, link } from "../../../../lib/audit/chain.mjs";

const COLUMNS = "id, stream, seq, at, prev_hash, hash";

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

const answer = (r) => ({
  id: r.id, stream: r.stream, seq: Number(r.seq), at: r.at, prevHash: r.prev_hash, hash: r.hash,
});

function event(input, head, ctx) {
  const row = {
    id: randomUUID(),
    stream: input.stream ?? "default",
    seq: head ? Number(head.seq) + 1 : 1,
    actor: input.actor.trim(),
    action: input.action.trim(),
    entity_type: input.entityType ?? null,
    entity_id: input.entityId ?? null,
    before_json: canonicalJson(input.before),
    after_json: canonicalJson(input.after),
    meta_json: canonicalJson(input.meta),
    at: new Date(ctx?.now ?? Date.now()).toISOString(),
    prev_hash: head ? head.hash : GENESIS,
    step_key: ctx?.stepKey ?? null,
  };
  if (!row.actor || !row.action) throw fail("invalid_input", "actor and action must not be blank");
  row.hash = link(row.prev_hash, row);
  return row;
}

const conflict = (err) =>
  err?.code === "sql_expect_failed" || /unique|duplicate key/i.test(String(err?.message ?? ""));

// Appends once on the head it reads; null when another append took that seq first.
async function attempt(input, ctx, stream) {
  const { rows } = await ctx.sql(
    "SELECT seq, hash FROM blok_audit_events WHERE stream = $1 ORDER BY seq DESC LIMIT 1",
    [stream],
  );
  const row = event(input, rows[0], ctx);
  const values = [row.id, row.stream, row.seq, row.actor, row.action, row.entity_type, row.entity_id,
    row.before_json, row.after_json, row.meta_json, row.at, row.prev_hash, row.hash, row.step_key];
  try {
    await ctx.sql([{
      sql: `INSERT INTO blok_audit_events
              (id, stream, seq, actor, action, entity_type, entity_id, before_json, after_json, meta_json, at, prev_hash, hash, step_key)
            SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14
             WHERE COALESCE((SELECT MAX(seq) FROM blok_audit_events WHERE stream = $2), 0) = $3 - 1`,
      params: values,
      expect: { rows: 1 },
    }]);
  } catch (err) {
    if (conflict(err)) return null;
    throw err;
  }
  return row;
}

// A few quick tries on the new head before giving up: inside a `transaction` block on Postgres the
// lost insert aborts the transaction, so the next try fails too and the step answers append_conflict.
const TRIES = 4;
const pause = (n) => new Promise((resolve) => setTimeout(resolve, Math.floor(Math.random() * 10 * n)));

export default async function execute(input, ctx) {
  const stream = input.stream ?? "default";
  if (ctx?.stepKey) {
    const { rows } = await ctx.sql(`SELECT ${COLUMNS} FROM blok_audit_events WHERE step_key = $1`, [ctx.stepKey]);
    if (rows[0]) return answer(rows[0]);
  }
  for (let n = 1; n <= TRIES; n++) {
    let row = null;
    try {
      row = await attempt(input, ctx, stream);
    } catch (err) {
      if (n === 1 || err?.code === "invalid_input") throw err;
    }
    if (row) return answer(row);
    if (n < TRIES) await pause(n);
  }
  throw fail("append_conflict", `other appends kept taking the next seq of stream ${stream}; nothing was written`);
}
