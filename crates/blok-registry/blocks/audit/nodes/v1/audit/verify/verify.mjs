// audit/verify@1 (@blok/audit, ADR 0044): recomputes the hash chain of one stream (or every stream)
// from its first event and checks it against the seals audit/seal@1 recorded and the anchors given
// (seals kept outside the database: what audit/anchor@1 sent, given back by the app). Reads only.
// Answers ok, or the first broken event: its seq and why (missing, hash_mismatch, prev_mismatch,
// seal_mismatch, truncated), how many breaks, and how many seals no anchor accepted yet.
import { walk } from "../../../../lib/audit/chain.mjs";

async function streams(ctx, input) {
  if (input.stream) return [input.stream];
  const { rows } = await ctx.sql(
    "SELECT stream FROM blok_audit_events UNION SELECT stream FROM blok_audit_seals ORDER BY stream",
    [],
  );
  const named = new Set(rows.map((r) => r.stream));
  for (const a of input.anchors ?? []) named.add(a.stream);
  return [...named].sort();
}

async function heads(ctx, stream, anchors) {
  const { rows } = await ctx.sql("SELECT seq, hash FROM blok_audit_seals WHERE stream = $1 ORDER BY seq", [stream]);
  return [
    ...rows.map((s) => ({ seq: Number(s.seq), hash: s.hash, from: `seal ${s.seq}` })),
    ...anchors.filter((a) => a.stream === stream).map((a) => ({ seq: a.seq, hash: a.hash, from: `the anchor for ${a.seq}` })),
  ];
}

// Seals of the streams checked that no anchor accepted yet: what a rewrite of both tables could
// still hide from the anchors.
async function unanchored(ctx, input) {
  const { rows } = await ctx.sql(
    `SELECT COUNT(*) AS n FROM blok_audit_seals s
       LEFT JOIN blok_audit_anchors a ON a.stream = s.stream AND a.seq = s.seq
      WHERE a.accepted_at IS NULL AND ($1 = '' OR s.stream = $1)`,
    [input.stream ?? ""],
  );
  return Number(rows[0].n);
}

export default async function execute(input, ctx) {
  const anchors = input.anchors ?? [];
  let checked = 0;
  let breaks = 0;
  let broken = null;
  const reached = [];
  const names = await streams(ctx, input);
  for (const stream of names) {
    const chain = await walk(ctx, stream, { heads: await heads(ctx, stream, anchors) });
    checked += chain.checked;
    breaks += chain.count;
    broken ??= chain.first;
    reached.push({ stream, seq: chain.head.seq, hash: chain.head.seq ? chain.head.hash : null });
  }
  return {
    ok: breaks === 0, streams: names.length, checked, breaks, broken, heads: reached,
    unanchored: await unanchored(ctx, input),
  };
}
