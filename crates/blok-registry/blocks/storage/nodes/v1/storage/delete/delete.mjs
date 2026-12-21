// Official @blok/storage object delete (adapter: {{ADAPTER}}).
// s3 and r2: sends DELETE on an AWS Signature V4 presigned URL for `<endpoint>/<bucket>/<key>`
// (S3 answers 204 whether or not the object was there). local keeps no objects: nothing to delete.
import { checkedKey, objectPath, presign, settings } from "../lib/sigv4.mjs";

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

export default async function execute(input, ctx) {
  const key = checkedKey(input.key);
  if ("{{ADAPTER}}" === "local") return { deleted: false };
  const s = settings("{{ADAPTER}}", ctx?.connections?.storage);
  const nowMs = typeof ctx?.now === "number" ? ctx.now : Date.now();
  const url = presign({ ...s, method: "DELETE", path: objectPath(s.endpoint, s.bucket, key), expiresInSec: 60, nowMs });
  let res;
  try {
    res = await fetch(url, { method: "DELETE", signal: AbortSignal.timeout(8000), redirect: "manual" });
  } catch (e) {
    throw fail(e?.name === "TimeoutError" ? "timeout" : "upstream_unavailable", `Object storage unreachable: ${e?.message || e}`);
  }
  if (res.status === 204 || res.status === 200 || res.status === 404) return { deleted: true };
  if (res.status === 401 || res.status === 403) throw fail("forbidden", `Object storage refused the delete (HTTP ${res.status}).`);
  if (res.status === 429 || res.status === 503) throw fail("rate_limited", `Object storage is throttling (HTTP ${res.status}).`);
  if (res.status >= 500) throw fail("upstream_unavailable", `Object storage answered HTTP ${res.status}.`);
  throw fail("provider_rejected", `Object storage refused the delete (HTTP ${res.status}).`);
}
