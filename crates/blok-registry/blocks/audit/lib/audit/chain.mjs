// The audit chain of @blok/audit (ADR 0044), shared by audit/append@1, audit/seal@1 and audit/verify@1
// so all three encode an event alike. Generalised from HybridPay's ledger chain, without its payment rules.
//
// Per stream, event n carries prev_hash = hash of event n-1 (64 zeros for n = 1) and
// hash = sha256(prev_hash || canonical(event n)), hex. canonical() reads only text and integers the
// database stores as written (before/after/meta are stored as canonical JSON text), so a restore on
// another database, SQLite or Postgres, recomputes the same hashes.
import { createHash } from "node:crypto";

export const GENESIS = "0".repeat(64);
const PAGE = 1000;

export const COLUMNS =
  "id, stream, seq, actor, action, entity_type, entity_id, before_json, after_json, meta_json, at, prev_hash, hash";

// JSON text with object keys sorted at every level: the same value always gives the same text.
export function canonicalJson(value) {
  if (value === undefined) return null;
  return JSON.stringify(sortKeys(value));
}

function sortKeys(value) {
  if (Array.isArray(value)) return value.map((item) => (item === undefined ? null : sortKeys(item)));
  if (value === null || typeof value !== "object") return value;
  const out = {};
  for (const key of Object.keys(value).sort()) if (value[key] !== undefined) out[key] = sortKeys(value[key]);
  return out;
}

const text = (v) => (v === undefined || v === null ? null : String(v));

// The bytes an event's hash covers, in a fixed order. step_key is bookkeeping, not part of the event.
export function canonical(r) {
  return JSON.stringify([
    Number(r.seq), String(r.stream), String(r.id), String(r.actor), String(r.action),
    text(r.entity_type), text(r.entity_id), text(r.before_json), text(r.after_json), text(r.meta_json),
    String(r.at),
  ]);
}

export const link = (prev, r) => createHash("sha256").update(String(prev)).update(canonical(r)).digest("hex");

// Walks a stream's events in seq order after `after`, recomputing every link. `prev` is the stored
// hash of event `after` (GENESIS when after is 0), or null to skip the first row's link. `heads` are
// hashes recorded earlier ({ seq, hash, from }: seals, or anchors kept outside the database); each must
// still match its event, and one past the last event means the end of the chain was cut.
// Answers how many events it read, the head it reached, the first break and how many it found.
export async function walk(ctx, stream, { after = 0, prev = GENESIS, heads = [] } = {}) {
  const pinned = new Map();
  for (const h of heads) pinned.set(Number(h.seq), [...(pinned.get(Number(h.seq)) ?? []), h]);
  const found = { first: null, count: 0 };
  const report = (b) => {
    found.first ??= b;
    found.count += 1;
  };
  let expected = after + 1;
  let last = after;
  let lastHash = prev ?? null;
  let checked = 0;
  for (;;) {
    const { rows } = await ctx.sql(
      `SELECT ${COLUMNS} FROM blok_audit_events WHERE stream = $1 AND seq > $2 ORDER BY seq LIMIT ${PAGE}`,
      [stream, last],
    );
    for (const r of rows) {
      const seq = Number(r.seq);
      if (seq !== expected) {
        report(broken(stream, expected, null, "missing", `no event ${expected} in stream ${stream}; the next one is ${seq}`));
        prev = null; // the hash this row chains to is gone: its link cannot be checked
      }
      const own = rowBreak(stream, r, seq, prev, pinned.get(seq) ?? []);
      if (own) report(own);
      prev = r.hash; // the next link is checked against this stored hash, whatever this one gave
      expected = seq + 1;
      last = seq;
      lastHash = r.hash;
      checked += 1;
    }
    if (rows.length < PAGE) break;
  }
  for (const h of heads.filter((x) => Number(x.seq) > last).sort((a, b) => Number(a.seq) - Number(b.seq)))
    report(broken(stream, Number(h.seq), null, "truncated", `${h.from} names event ${h.seq}; stream ${stream} ends at ${last}`));
  return { checked, head: { seq: last, hash: lastHash }, first: found.first, count: found.count };
}

// A row's own break, the first that applies: its content (hash), its link to the row before, or a
// recorded head that names another hash for it.
function rowBreak(stream, r, seq, prev, heads) {
  const at = (reason, detail) => broken(stream, seq, r.id, reason, detail);
  const hash = link(r.prev_hash, r);
  if (hash !== r.hash) return at("hash_mismatch", `event ${seq} holds ${r.hash}; its content gives ${hash}`);
  if (prev !== null && r.prev_hash !== prev)
    return at("prev_mismatch", `event ${seq} chains to ${r.prev_hash}; the event before it holds ${prev}`);
  const other = heads.find((h) => String(h.hash).toLowerCase() !== r.hash);
  if (other) return at("seal_mismatch", `${other.from} names ${other.hash} for event ${seq}; the chain holds ${r.hash}`);
  return null;
}

const broken = (stream, seq, eventId, reason, detail) => ({ stream, seq, eventId, reason, detail });
