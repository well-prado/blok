// audit/ship@1 (@blok/audit 1.1.0): sends the seals not sent yet out of the database, so someone who
// can rewrite blok_audit_events and blok_audit_seals together is still caught: audit/verify@1 takes
// the copies back as anchors. The seal-store connection says where:
// - { url, token? }: POST <url> with the seal as JSON, `Authorization: Bearer <token>` and
//   `Idempotency-Key: blok-audit:<stream>:<seq>`, so a seal sent twice is stored once.
// - { url, region, accessKeyId, secretAccessKey, retainDays? }: an S3 bucket (url = the bucket's
//   endpoint, path style or virtual host): PUT audit-seals/<stream>/<seq>.json signed with AWS
//   Signature V4; with retainDays, under Object Lock COMPLIANCE until then (the bucket needs it on).
// Each seal taken records sent_at; a refused one keeps its error in send_error and is sent again on
// the next call. The same seal always sends the same bytes, so sending it again is safe.
import { createHash, createHmac } from "node:crypto";

const BATCH = 50;
const TIMEOUT_MS = 10_000;

const sha256hex = (data) => createHash("sha256").update(data).digest("hex");
const hmac = (key, data) => createHmac("sha256", key).update(data).digest();

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function store(ctx) {
  const conn = ctx?.connections?.["seal-store"] ?? {};
  let url;
  try {
    url = new URL(String(conn.url ?? ""));
  } catch {
    throw fail("store_not_configured", "The seal-store connection needs url (blokctl connection add).");
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") throw fail("store_not_configured", "seal-store url must be http(s).");
  const s3 = conn.accessKeyId != null || conn.secretAccessKey != null || conn.region != null;
  if (s3 && !(conn.accessKeyId && conn.secretAccessKey && conn.region)) {
    throw fail("store_not_configured", "An S3 seal-store needs region, accessKeyId and secretAccessKey.");
  }
  return { url, conn, s3 };
}

const encodePath = (path) =>
  path.split("/").map((part) => encodeURIComponent(part).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`)).join("/");

/** The headers of an S3 PUT signed with AWS Signature V4 (UNSIGNED nothing: the body's SHA-256 is signed). */
export function signS3Put({ url, region, accessKeyId, secretAccessKey, key, body, headers, now }) {
  const amzDate = new Date(now).toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
  const day = amzDate.slice(0, 8);
  const path = encodePath(`${url.pathname.replace(/\/$/, "")}/${key}`);
  const all = { ...headers, host: url.host, "x-amz-content-sha256": sha256hex(body), "x-amz-date": amzDate };
  const names = Object.keys(all).map((n) => n.toLowerCase()).sort();
  const lower = Object.fromEntries(Object.entries(all).map(([n, v]) => [n.toLowerCase(), String(v).trim()]));
  const canonical = ["PUT", path, "", ...names.map((n) => `${n}:${lower[n]}`), "", names.join(";"), lower["x-amz-content-sha256"]].join("\n");
  const scope = `${day}/${region}/s3/aws4_request`;
  const toSign = ["AWS4-HMAC-SHA256", amzDate, scope, sha256hex(canonical)].join("\n");
  const signingKey = ["s3", "aws4_request"].reduce(hmac, hmac(hmac(`AWS4${secretAccessKey}`, day), region));
  const signature = createHmac("sha256", signingKey).update(toSign).digest("hex");
  const authorization = `AWS4-HMAC-SHA256 Credential=${accessKeyId}/${scope}, SignedHeaders=${names.join(";")}, Signature=${signature}`;
  return { path, headers: { ...all, authorization } };
}

function request(target, seal, now) {
  const body = JSON.stringify({ stream: seal.stream, seq: Number(seal.seq), hash: seal.hash, sealedAt: seal.sealed_at });
  const { url, conn, s3 } = target;
  if (!s3) {
    const headers = { "content-type": "application/json", "idempotency-key": `blok-audit:${seal.stream}:${seal.seq}` };
    if (conn.token) headers.authorization = `Bearer ${conn.token}`;
    return { url: url.href, method: "POST", headers, body };
  }
  const headers = { "content-type": "application/json", "content-md5": createHash("md5").update(body).digest("base64") };
  const days = Number(conn.retainDays ?? 0);
  if (days > 0) {
    headers["x-amz-object-lock-mode"] = "COMPLIANCE";
    headers["x-amz-object-lock-retain-until-date"] = new Date(Date.parse(seal.sealed_at) + days * 86_400_000).toISOString();
  }
  const key = `audit-seals/${seal.stream}/${seal.seq}.json`;
  const signed = signS3Put({ ...conn, url, key, body, headers, now });
  return { url: `${url.origin}${signed.path}`, method: "PUT", headers: signed.headers, body };
}

async function send(target, seal, now) {
  const req = request(target, seal, now);
  const { host: _host, ...headers } = req.headers;
  try {
    const res = await fetch(req.url, { method: req.method, headers, body: req.body, redirect: "manual", signal: AbortSignal.timeout(TIMEOUT_MS) });
    if (res.status >= 200 && res.status < 300) return null;
    const detail = (await res.text().catch(() => "")).slice(0, 200).replace(/\s+/g, " ");
    return `http ${res.status}${detail ? `: ${detail}` : ""}`;
  } catch (err) {
    return String(err?.name === "TimeoutError" ? "timeout" : err?.message ?? err).slice(0, 200);
  }
}

export default async function execute(input, ctx) {
  const target = store(ctx);
  const now = ctx?.now ?? Date.now();
  const limit = Math.min(Math.max(Number(input?.limit ?? BATCH), 1), 500);
  const { rows } = await ctx.sql(
    "SELECT stream, seq, hash, sealed_at FROM blok_audit_seals WHERE sent_at IS NULL ORDER BY sealed_at, stream, seq LIMIT $1",
    [limit],
  );
  const sent = [];
  const failed = [];
  for (const seal of rows) {
    const error = await send(target, seal, now);
    const at = new Date(now).toISOString();
    await ctx.sql("UPDATE blok_audit_seals SET sent_at = $1, send_error = $2 WHERE stream = $3 AND seq = $4", [
      error ? null : at, error, seal.stream, seal.seq,
    ]);
    (error ? failed : sent).push(error ? { stream: seal.stream, seq: Number(seal.seq), error } : { stream: seal.stream, seq: Number(seal.seq) });
  }
  return { sent, failed, failedCount: failed.length };
}
