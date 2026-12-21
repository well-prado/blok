// Official @blok/storage presigned upload URL (adapter: {{ADAPTER}}).
// s3 and r2: an AWS Signature V4 query-presigned PUT (path-style, `<endpoint>/<bucket>/<key>`)
// from the `storage` connection's accessKeyId, secretAccessKey, bucket, region and endpoint, which
// S3 and R2 accept as is. local: a URL signed with the connection `secret` for tests and dev
// fixtures; no server takes uploads on it. Keys that climb out of their folder are refused.
import { createHmac } from "node:crypto";
import { checkedKey, objectPath, presign, settings } from "../lib/sigv4.mjs";

const EXPIRES_IN_SEC = 900;

export default async function execute(input, ctx) {
  const key = checkedKey(input.key);
  const nowMs = typeof ctx?.now === "number" ? ctx.now : Date.now();
  const conn = ctx?.connections?.storage;
  if ("{{ADAPTER}}" !== "local") {
    const s = settings("{{ADAPTER}}", conn);
    const uploadUrl = presign({ ...s, method: "PUT", path: objectPath(s.endpoint, s.bucket, key), expiresInSec: EXPIRES_IN_SEC, nowMs });
    return { uploadUrl, expiresInSec: EXPIRES_IN_SEC };
  }
  const secret = conn?.secret;
  if (!secret) {
    const err = new Error("The storage connection has no `secret` field. Run: blokctl connection add local --name storage --field secret=<signing key>");
    err.code = "invalid_input";
    throw err;
  }
  const expiresAt = Math.floor(nowMs / 1000) + EXPIRES_IN_SEC;
  const contentType = String(input.contentType || "application/octet-stream");
  const endpoint = (conn?.endpoint || "https://storage.local/local").replace(/\/+$/, "");
  const sig = createHmac("sha256", secret).update(`PUT\n${key}\n${contentType}\n${expiresAt}`).digest("hex");
  const encodedKey = key.split("/").map(encodeURIComponent).join("/");
  return {
    uploadUrl: `${endpoint}/${encodedKey}?expires=${expiresAt}&contentType=${encodeURIComponent(contentType)}&sig=${sig}`,
    expiresInSec: EXPIRES_IN_SEC,
  };
}
