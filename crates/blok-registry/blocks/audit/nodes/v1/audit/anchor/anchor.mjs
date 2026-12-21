// audit/anchor@1 (@blok/audit 1.1.0, ADR 0044 §4): ships seals out of the database. Someone who can
// rewrite blok_audit_events and blok_audit_seals together can make them agree again; a copy of each
// seal kept where they cannot write (an object store under a retention lock, a log service, another
// company's API) is what audit/verify@1 compares the chain with. Modelled on HybridPay's ledger head
// (ops/ledger-head: one head a day into an S3 bucket under Object Lock, COMPLIANCE mode).
//
// Each seal no anchor accepted yet (oldest first) is POSTed to the connection's `url` as JSON
// {"hash","sealedAt","seq","stream"} with `Idempotency-Key: blok-audit:<stream>:<seq>` (a seal never
// changes, so a repeat is the same body under the same key), `Authorization: Bearer <token>` when the
// connection has `token`, and `X-Blok-Signature: sha256=<HMAC-SHA256(secret, body)>` when it has
// `secret`. A 2xx is recorded in blok_audit_anchors (accepted_at, the start of the answer as
// `receipt`); anything else is recorded as the seal's last error and fails the step, so the run shows
// it: a 408, 429, 5xx or no answer is anchor_unreachable (retried), any other answer anchor_refused.
// Without the connection (or its url) nothing is sent: configured is false.
import { createHmac } from "node:crypto";
import { canonicalJson } from "../../../../lib/audit/chain.mjs";

const TIMEOUT_MS = 10_000;
const RECEIPT = 500;

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function target(ctx) {
  const c = ctx?.connections?.anchor ?? {};
  if (!c.url) return null;
  let url;
  try {
    url = new URL(String(c.url));
  } catch {
    throw fail("anchor_refused", 'connection "audit-anchor" has a url that does not parse');
  }
  if (url.protocol !== "https:" && url.protocol !== "http:")
    throw fail("anchor_refused", 'connection "audit-anchor" needs an http(s) url');
  return { url: url.toString(), token: c.token || null, secret: c.secret || null };
}

async function due(ctx, stream, limit) {
  const { rows } = await ctx.sql(
    `SELECT s.stream AS stream, s.seq AS seq, s.hash AS hash, s.sealed_at AS sealed_at
       FROM blok_audit_seals s
       LEFT JOIN blok_audit_anchors a ON a.stream = s.stream AND a.seq = s.seq
      WHERE a.accepted_at IS NULL AND ($1 = '' OR s.stream = $1)
      ORDER BY s.sealed_at, s.stream, s.seq
      LIMIT ${limit}`,
    [stream ?? ""],
  );
  return rows.map((r) => ({ stream: r.stream, seq: Number(r.seq), hash: r.hash, sealedAt: r.sealed_at }));
}

async function pending(ctx, stream) {
  const { rows } = await ctx.sql(
    `SELECT COUNT(*) AS n FROM blok_audit_seals s
       LEFT JOIN blok_audit_anchors a ON a.stream = s.stream AND a.seq = s.seq
      WHERE a.accepted_at IS NULL AND ($1 = '' OR s.stream = $1)`,
    [stream ?? ""],
  );
  return Number(rows[0].n);
}

// One send, answered as what the anchor did: accepted, or a failure with its error code.
async function send(anchor, head) {
  const body = canonicalJson(head);
  const headers = { "content-type": "application/json", "idempotency-key": `blok-audit:${head.stream}:${head.seq}` };
  if (anchor.token) headers.authorization = `Bearer ${anchor.token}`;
  if (anchor.secret) headers["x-blok-signature"] = `sha256=${createHmac("sha256", anchor.secret).update(body).digest("hex")}`;
  let r;
  try {
    r = await fetch(anchor.url, { method: "POST", headers, body, redirect: "manual", signal: AbortSignal.timeout(TIMEOUT_MS) });
  } catch (e) {
    const why = e?.name === "TimeoutError" ? "timeout" : String(e?.cause?.code ?? e?.code ?? e?.name ?? e).slice(0, 200);
    return { ok: false, status: null, code: "anchor_unreachable", error: why };
  }
  const text = (await r.text().catch(() => "")).slice(0, RECEIPT);
  if (r.status >= 200 && r.status < 300) return { ok: true, status: r.status, receipt: text };
  const busy = r.status === 408 || r.status === 429 || r.status >= 500;
  return { ok: false, status: r.status, code: busy ? "anchor_unreachable" : "anchor_refused", error: `http ${r.status} ${text}`.trim().slice(0, RECEIPT) };
}

const RECORD = `INSERT INTO blok_audit_anchors (stream, seq, hash, attempts, accepted_at, status, last_error, receipt, updated_at)
  VALUES ($1, $2, $3, 1, $4, CAST($5 AS INTEGER), $6, $7, $8)
  ON CONFLICT (stream, seq) DO UPDATE SET attempts = blok_audit_anchors.attempts + 1,
    accepted_at = COALESCE(blok_audit_anchors.accepted_at, excluded.accepted_at), status = excluded.status,
    last_error = excluded.last_error, receipt = COALESCE(excluded.receipt, blok_audit_anchors.receipt),
    updated_at = excluded.updated_at`;

async function record(ctx, head, out) {
  const now = new Date(ctx?.now ?? Date.now()).toISOString();
  await ctx.sql(RECORD, [head.stream, head.seq, head.hash, out.ok ? now : null, out.status, out.ok ? null : out.error, out.ok ? out.receipt : null, now]);
}

export default async function execute(input, ctx) {
  const anchor = target(ctx);
  const stream = input?.stream ?? null;
  if (!anchor) return { configured: false, anchored: [], pending: await pending(ctx, stream) };
  const anchored = [];
  for (const head of await due(ctx, stream, input?.limit ?? 100)) {
    const out = await send(anchor, head);
    await record(ctx, head, out);
    if (!out.ok)
      throw fail(out.code, `the anchor did not take seal ${head.stream}:${head.seq} (${out.error}); ${anchored.length} sent before it`);
    anchored.push({ stream: head.stream, seq: head.seq, hash: head.hash, status: out.status });
  }
  return { configured: true, anchored, pending: await pending(ctx, stream) };
}
