// AWS Signature Version 4 query presigning for S3 and R2 (path-style URLs), shared by the
// @blok/storage nodes. https://docs.aws.amazon.com/AmazonS3/latest/API/sigv4-query-string-auth.html
import { createHash, createHmac } from "node:crypto";

const hmac = (key, text) => createHmac("sha256", key).update(text, "utf8").digest();
const sha256 = (text) => createHash("sha256").update(text, "utf8").digest("hex");
const encode = (text) =>
  encodeURIComponent(text).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);

/** The object's path, `/<bucket>/<key>` under the endpoint's own path, each segment encoded. */
export function objectPath(endpoint, bucket, key) {
  const base = new URL(endpoint).pathname.replace(/\/+$/, "");
  const segments = [bucket, ...key.split("/")].filter((s) => s !== "").map(encode);
  return `${base}/${segments.join("/")}`;
}

/**
 * A URL that lets its holder send `method` to `path` on `endpoint` until `expiresInSec` after
 * `nowMs`: { endpoint, region, accessKeyId, secretAccessKey, method, path, expiresInSec, nowMs }.
 */
export function presign(o) {
  const url = new URL(o.endpoint);
  const amzDate = new Date(o.nowMs).toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
  const day = amzDate.slice(0, 8);
  const scope = `${day}/${o.region}/s3/aws4_request`;
  const params = {
    "X-Amz-Algorithm": "AWS4-HMAC-SHA256",
    "X-Amz-Credential": `${o.accessKeyId}/${scope}`,
    "X-Amz-Date": amzDate,
    "X-Amz-Expires": String(o.expiresInSec),
    "X-Amz-SignedHeaders": "host",
  };
  const query = Object.keys(params)
    .sort()
    .map((k) => `${encode(k)}=${encode(params[k])}`)
    .join("&");
  const canonical = [o.method, o.path, query, `host:${url.host}`, "", "host", "UNSIGNED-PAYLOAD"].join("\n");
  const toSign = ["AWS4-HMAC-SHA256", amzDate, scope, sha256(canonical)].join("\n");
  let key = hmac(`AWS4${o.secretAccessKey}`, day);
  for (const part of [o.region, "s3", "aws4_request"]) key = hmac(key, part);
  const signature = createHmac("sha256", key).update(toSign, "utf8").digest("hex");
  return `${url.protocol}//${url.host}${o.path}?${query}&X-Amz-Signature=${signature}`;
}

/** The S3/R2 settings of the `storage` connection, or an `invalid_input` error naming what is missing. */
export function settings(adapter, conn) {
  const c = conn || {};
  const region = c.region || (adapter === "r2" ? "auto" : "us-east-1");
  const endpoint =
    c.endpoint ||
    (adapter === "r2" && c.accountId ? `https://${c.accountId}.r2.cloudflarestorage.com` : null) ||
    (adapter === "s3" ? `https://s3.${region}.amazonaws.com` : null);
  const missing = ["accessKeyId", "secretAccessKey", "bucket"].filter((f) => !c[f]);
  if (!endpoint) missing.push(adapter === "r2" ? "endpoint (or accountId)" : "endpoint");
  if (missing.length > 0) {
    const err = new Error(
      `The storage connection lacks ${missing.join(", ")}. Run: blokctl connection add ${adapter} --name storage --field accessKeyId=.. --field secretAccessKey=.. --field bucket=..`,
    );
    err.code = "invalid_input";
    throw err;
  }
  return { region, endpoint: endpoint.replace(/\/+$/, ""), bucket: c.bucket, accessKeyId: c.accessKeyId, secretAccessKey: c.secretAccessKey };
}

/** An object key, or an `invalid_input` error for an empty, absolute or climbing one. */
export function checkedKey(raw) {
  const key = String(raw || "").trim();
  if (!key || key.startsWith("/") || key.includes("..") || key.includes("\0")) {
    const err = new Error("Invalid object storage key.");
    err.code = "invalid_input";
    throw err;
  }
  return key;
}
