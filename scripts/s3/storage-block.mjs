// The nodes of @blok/storage as an app ejects them (adapter s3), and Bun's S3 client, which the
// catalog's `s3` connector uses, against an S3 server (part of scripts/s3-parity.sh).
import { mkdtempSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const block = join(import.meta.dir, "../../crates/blok-registry/blocks/storage/nodes/v1/storage");
const out = mkdtempSync(join(tmpdir(), "s3-parity-"));
for (const file of ["lib/sigv4.mjs", "presign/presign.mjs", "delete/delete.mjs"]) {
  mkdirSync(join(out, file, ".."), { recursive: true });
  writeFileSync(join(out, file), readFileSync(join(block, file), "utf8").replaceAll("{{ADAPTER}}", "s3"));
}
const presign = (await import(join(out, "presign/presign.mjs"))).default;
const remove = (await import(join(out, "delete/delete.mjs"))).default;

const conn = {
  endpoint: process.env.S3_ENDPOINT,
  accessKeyId: process.env.S3_ACCESS_KEY,
  secretAccessKey: process.env.S3_SECRET_KEY,
  bucket: "storage-block",
};
const s3 = new Bun.S3Client(conn);
const ctx = { connections: { storage: conn } };
const same = (got, want) => {
  if (got !== want) throw new Error(`${got} is not ${want}`);
};

const key = "avatars/user 1/foto é.png";
const { uploadUrl } = await presign({ key, contentType: "image/png" }, ctx);
same((await fetch(uploadUrl, { method: "PUT", body: "png", headers: { "content-type": "image/png" } })).status, 200);
same(await s3.file(key).text(), "png");
same((await s3.file(key).stat()).type, "image/png");
same((await remove({ key }, ctx)).deleted, true);
same(await s3.file(key).exists(), false);

const big = new Uint8Array(12 << 20).map((_, i) => i % 251);
const writer = s3.file("big").writer({ partSize: 5 << 20 });
writer.write(big);
await writer.end();
same(Bun.hash(await s3.file("big").bytes()), Bun.hash(big));
await s3.file("big").delete();
console.log("@blok/storage and Bun ok");
