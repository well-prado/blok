// audit/seal@1 (@blok/audit, ADR 0044): records the head of each stream that grew since its last seal
// (cron-friendly: run it every few minutes). Before sealing, it rechecks the events since the last
// seal, from that sealed event on, so a seal never blesses a chain that was already edited: such a
// stream is left unsealed and named in `refused`. Two replicas sealing at once write one seal (the
// (stream, seq) key; ON CONFLICT DO NOTHING). audit/anchor@1, the next step of the seal workflow,
// sends each seal out of the database to catch someone who can also rewrite blok_audit_seals;
// audit/verify@1 takes those copies back as anchors.
import { GENESIS, walk } from "../../../../lib/audit/chain.mjs";

const MAX_STREAMS = 100;

async function due(ctx, stream) {
  const { rows } = await ctx.sql(
    `SELECT e.stream AS stream, MAX(e.seq) AS head,
            (SELECT MAX(s.seq) FROM blok_audit_seals s WHERE s.stream = e.stream) AS sealed
       FROM blok_audit_events e
      WHERE ($1 = '' OR e.stream = $1)
      GROUP BY e.stream
     HAVING MAX(e.seq) > COALESCE((SELECT MAX(s.seq) FROM blok_audit_seals s WHERE s.stream = e.stream), 0)
      ORDER BY e.stream
      LIMIT ${MAX_STREAMS}`,
    [stream ?? ""],
  );
  return rows;
}

async function sealOne(ctx, stream, sealedSeq) {
  let from = { after: 0, prev: GENESIS, heads: [] };
  if (sealedSeq) {
    const { rows } = await ctx.sql("SELECT seq, hash FROM blok_audit_seals WHERE stream = $1 AND seq = $2", [stream, sealedSeq]);
    const last = rows[0];
    from = { after: sealedSeq - 1, prev: null, heads: [{ seq: sealedSeq, hash: last.hash, from: `seal ${sealedSeq}` }] };
  }
  const chain = await walk(ctx, stream, from);
  if (chain.first) return { refused: { stream, seq: chain.first.seq, reason: chain.first.reason } };
  await ctx.sql(
    "INSERT INTO blok_audit_seals (stream, seq, hash, sealed_at) VALUES ($1, $2, $3, $4) ON CONFLICT (stream, seq) DO NOTHING",
    [stream, chain.head.seq, chain.head.hash, new Date(ctx?.now ?? Date.now()).toISOString()],
  );
  return { sealed: { stream, seq: chain.head.seq, hash: chain.head.hash } };
}

export default async function execute(input, ctx) {
  const sealed = [];
  const refused = [];
  for (const row of await due(ctx, input?.stream)) {
    const sealedSeq = row.sealed === null || row.sealed === undefined ? 0 : Number(row.sealed);
    const out = await sealOne(ctx, row.stream, sealedSeq);
    if (out.sealed) sealed.push(out.sealed);
    else refused.push(out.refused);
  }
  return { sealed, refused };
}
