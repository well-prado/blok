// Official @blok/webhooks HMAC-SHA256 outbound delivery handler (adapter: {{ADAPTER}}).
// Signs the payload with `X-Blok-Signature: t=<ts>,v1=<hex>` using the `webhooks` connection secret,
// POSTs it, and audits the delivery in the project database (`ctx.sql`).
// Its tables come from the block's migration (migrations/NNNN_blok_webhooks.sql); it runs no DDL.
import { createHmac, randomUUID } from "node:crypto";
import { lookup } from "node:dns/promises";
import http from "node:http";
import https from "node:https";
import { isIP } from "node:net";

// The receiver must be on the public internet: a webhook URL comes from a user, so it must not
// reach the server's own network (cloud metadata at 169.254.169.254, loopback, private ranges).
// BLOK_HTTP_ALLOW_PRIVATE=1 (or, for webhooks, the connection field allowPrivate=true) lets
// loopback and private addresses through, for local receivers in dev; metadata and link-local
// addresses are always refused. Redirects are not followed.
async function assertPublicUrl(raw, allowPrivate = false) {
  const host = new URL(raw).hostname.replace(/^\[|\]$/g, "");
  const found = isIP(host) ? [{ address: host, family: isIP(host) }] : await lookup(host, { all: true, verbatim: true });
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
  return found;
}

function addressKind(address) {
  let a = address.toLowerCase().replace(/%.*$/, "");
  a = embeddedIpv4(a) ?? a;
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

// The IPv4 address an IPv6 one carries, which a dual-stack socket or a NAT64 gateway reaches:
// mapped (::ffff:a.b.c.d, which URL parsing writes ::ffff:7f00:1), compatible (::a.b.c.d) and
// NAT64 (64:ff9b::/96, 64:ff9b:1::/48).
function embeddedIpv4(a) {
  if (isIP(a) !== 6) return null;
  const dotted = a.match(/^(.*:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
  if (dotted) {
    const [p, q, r, t] = dotted.slice(2).map(Number);
    a = `${dotted[1]}${((p << 8) | q).toString(16)}:${((r << 8) | t).toString(16)}`;
  }
  const [left, right] = a.includes("::") ? a.split("::") : [a, null];
  const head = left ? left.split(":") : [];
  const tail = right ? right.split(":") : [];
  const fill = right === null ? [] : Array(8 - head.length - tail.length).fill("0");
  const h = [...head, ...fill, ...tail].map((x) => parseInt(x, 16));
  const zeros = (from, to) => h.slice(from, to).every((x) => x === 0);
  const mapped = zeros(0, 5) && h[5] === 0xffff;
  const compatible = zeros(0, 6) && (h[6] !== 0 || h[7] > 1);
  const nat64 = h[0] === 0x64 && h[1] === 0xff9b && (zeros(2, 6) || h[2] === 1);
  if (!mapped && !compatible && !nat64) return null;
  return [h[6] >> 8, h[6] & 255, h[7] >> 8, h[7] & 255].join(".");
}

// POSTs to an address that was checked, never to one the name leads to by then: a second DNS
// answer may differ from the first. Host and certificate stay those of the name.
function post(url, checked, headers, body, timeoutMs) {
  const lookup = (_host, options, done) =>
    options.all ? done(null, checked) : done(null, checked[0].address, checked[0].family);
  const { request } = url.toLowerCase().startsWith("https:") ? https : http;
  return new Promise((resolve, reject) => {
    const sent = request(url, { method: "POST", headers, agent: false, lookup, signal: AbortSignal.timeout(timeoutMs) }, (res) => {
      res.resume();
      resolve(res.statusCode);
    });
    sent.on("error", (cause) => reject(new Error(`The receiver did not answer: ${cause.message}`, { cause })));
    sent.end(body);
  });
}

export default async function execute(input, ctx) {
  const url = String(input.url || "").trim();
  if (!/^https?:\/\//i.test(url)) {
    const err = new Error("Webhook URL must start with http:// or https://");
    err.code = "invalid_input";
    throw err;
  }
  const checked = await assertPublicUrl(url, ["1", "true"].includes(String(ctx?.connections?.webhooks?.allowPrivate ?? "")));
  const deliveryId = `whd_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const event = String(input.event || "event");
  const rawBody = JSON.stringify({ id: deliveryId, event, data: input.payload ?? {} });
  const ts = Math.floor(Date.now() / 1000);
  // BLOK-174: an endpoint's own secret (stored by the app when the endpoint was registered) signs
  // its deliveries; the connection's `secret` is the fallback shared by every endpoint.
  const own = typeof input.secret === "string" && input.secret !== "" ? input.secret : null;
  const secret = own ?? ctx?.connections?.webhooks?.secret;
  if (!secret) {
    throw new Error("The webhooks connection has no `secret` field. Run: blokctl connection add webhooks --name webhooks --field secret=<signing secret>");
  }
  const sig = createHmac("sha256", secret).update(`${ts}.${rawBody}`).digest("hex");

  const status = await post(url, checked, {
    "content-type": "application/json",
    "x-blok-delivery": deliveryId,
    "x-blok-event": event,
    "x-blok-signature": `t=${ts},v1=${sig}`,
  }, rawBody, 8000);

  await ctx.sql(
    "INSERT INTO blok_webhook_deliveries (id, url, event, status, created_at) VALUES ($1, $2, $3, $4, $5)",
    [deliveryId, url, event, status, new Date().toISOString()],
  );
  return { deliveryId, status };
}
