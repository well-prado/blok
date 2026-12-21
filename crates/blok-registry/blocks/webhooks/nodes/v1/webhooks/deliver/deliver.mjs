// Official @blok/webhooks HMAC-SHA256 outbound delivery handler (adapter: {{ADAPTER}}).
// Signs the payload with `X-Blok-Signature: t=<ts>,v1=<hex>` using the `webhooks` connection secret,
// POSTs via fetch, and audits the delivery in the project database (`ctx.sql`).
// Its tables come from the block's migration (migrations/NNNN_blok_webhooks.sql); it runs no DDL.
import { createHmac, randomUUID } from "node:crypto";
import { lookup } from "node:dns/promises";
import { isIP } from "node:net";

// The receiver must be on the public internet: a webhook URL comes from a user, so it must not
// reach the server's own network (cloud metadata at 169.254.169.254, loopback, private ranges).
// BLOK_HTTP_ALLOW_PRIVATE=1 (or, for webhooks, the connection field allowPrivate=true) lets
// loopback and private addresses through, for local receivers in dev; metadata and link-local
// addresses are always refused. Redirects are not followed.
async function assertPublicUrl(raw, allowPrivate = false) {
  const host = new URL(raw).hostname.replace(/^\[|\]$/g, "");
  const found = isIP(host) ? [{ address: host }] : await lookup(host, { all: true, verbatim: true });
  const flag = (v) => ["1", "true"].includes(String(v ?? "").trim());
  const open = allowPrivate || flag(process.env.BLOK_HTTP_ALLOW_PRIVATE);
  for (const { address } of found) {
    const kind = addressKind(address);
    if (kind === "metadata" || (kind === "private" && !open)) {
      const err = new Error(`${host} resolves to ${address}, inside the server's own network: only public receivers are called`);
      err.code = "invalid_input";
      throw err;
    }
  }
}

function addressKind(address) {
  let a = address.toLowerCase();
  const mapped = a.match(/^::(?:ffff:)?(\d+\.\d+\.\d+\.\d+)$/);
  if (mapped) a = mapped[1];
  if (isIP(a) === 4) {
    const [p, q, r] = a.split(".").map(Number);
    if (p === 0 || p === 169 && q === 254 || p === 100 && q >= 64 && q < 128 || a === "168.63.129.16" || p >= 224) return "metadata";
    if (p === 127 || p === 10 || p === 172 && q >= 16 && q < 32 || p === 192 && q === 168 || p === 192 && q === 0 && r === 0) return "private";
    return "public";
  }
  if (a === "::" || /^fe[89ab]/.test(a) || /^ff/.test(a)) return "metadata";
  if (a === "::1" || /^f[cd]/.test(a) || /^fec/.test(a)) return "private";
  return "public";
}

export default async function execute(input, ctx) {
  const url = String(input.url || "").trim();
  if (!/^https?:\/\//i.test(url)) {
    const err = new Error("Webhook URL must start with http:// or https://");
    err.code = "invalid_input";
    throw err;
  }
  await assertPublicUrl(url, ["1", "true"].includes(String(ctx?.connections?.webhooks?.allowPrivate ?? "")));
  const deliveryId = `whd_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const event = String(input.event || "event");
  const rawBody = JSON.stringify({ id: deliveryId, event, data: input.payload ?? {} });
  const ts = Math.floor((ctx.now ?? Date.now()) / 1000);
  const secret = ctx?.connections?.webhooks?.secret;
  if (!secret) {
    throw new Error("The webhooks connection has no `secret` field. Run: blokctl connection add webhooks --name webhooks --field secret=<signing secret>");
  }
  const sig = createHmac("sha256", secret).update(`${ts}.${rawBody}`).digest("hex");

  const res = await fetch(url, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-blok-delivery": deliveryId,
      "x-blok-event": event,
      "x-blok-signature": `t=${ts},v1=${sig}`,
    },
    body: rawBody,
    signal: AbortSignal.timeout(8000),
    redirect: "manual",
  });

  await ctx.sql(
    "INSERT INTO blok_webhook_deliveries (id, url, event, status, created_at) VALUES ($1, $2, $3, $4, $5)",
    [deliveryId, url, event, res.status, new Date(ctx.now ?? Date.now()).toISOString()],
  );
  return { deliveryId, status: res.status };
}
