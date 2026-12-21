// Official @blok/notifications dispatcher (adapter: {{ADAPTER}}).
// Records every alert in the project database (`ctx.sql`) and POSTs it when the recipient is a URL.
// Its tables come from the block's migration (migrations/NNNN_blok_notifications.sql); it runs no DDL.
import { randomUUID } from "node:crypto";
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
  const recipient = String(input.recipient || "").trim();
  const message = String(input.message || "");
  const isWebhook = /^https?:\/\//i.test(recipient);
  let delivered = true;

  if (isWebhook) {
    await assertPublicUrl(recipient);
    const res = await fetch(recipient, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ recipient, message, sentAt: new Date(ctx.now ?? Date.now()).toISOString() }),
      signal: AbortSignal.timeout(5000),
      redirect: "manual",
    });
    delivered = res.ok;
  }

  await ctx.sql(
    "INSERT INTO blok_notifications (id, recipient, message, channel, delivered, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
    [randomUUID(), recipient, message, isWebhook ? "webhook" : "{{ADAPTER}}", delivered ? 1 : 0, new Date(ctx.now ?? Date.now()).toISOString()],
  );
  return { delivered };
}
