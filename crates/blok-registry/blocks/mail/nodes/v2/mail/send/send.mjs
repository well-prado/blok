// Official @blok/mail transactional sender (adapter: {{ADAPTER}}).
// Sends when its `mail` connection is filled: through the Resend API with an `apiKey` (adapter
// resend), through an SMTP server with a `host` (adapter smtp, smtp.mjs beside this file). Otherwise,
// in dev, writes `.eml` outbox files under `.blok/mail-outbox/` for inspection. Under `blokctl serve`
// (BLOK_MODE "serve") an empty connection fails with `mail_not_configured`, so production mail never
// vanishes into a file; under `blokctl test` (BLOK_MODE "test") nothing is written to the project.
// A failure says whether the mail may be sent again: `upstream_unavailable` and `rate_limited` are
// tried again by the run, `maybe_sent` never is.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

function findProjectRoot(url) {
  let dir = dirname(fileURLToPath(url));
  for (let i = 0; i < 8; i += 1) {
    if (existsSync(resolve(dir, "blok.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return process.cwd();
}
const PROJECT_ROOT = findProjectRoot(import.meta.url);

const failure = (code, message) => Object.assign(new Error(message), { code });

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

// What Resend's refusal means. A retry carries the same idempotency key, so it mails nobody twice.
function refused(res, { name, message }) {
  const text = `Resend answered HTTP ${res.status}${name ? ` ${name}` : ""}${message ? `: ${String(message).slice(0, 300)}` : ""}`;
  if (res.status >= 500 || name === "concurrent_idempotent_requests") return failure("upstream_unavailable", text);
  if (res.status === 401 || /_api_key$/.test(name ?? "")) return failure("unauthorized", text);
  if (/_quota_exceeded$/.test(name ?? "")) return failure("quota_exceeded", text);
  if (res.status !== 429) return failure("provider_rejected", text);
  const seconds = Number(res.headers.get("retry-after"));
  return Object.assign(failure("rate_limited", text), seconds > 0 ? { retryAfterMs: seconds * 1000 } : {});
}

export default async function execute(input, ctx) {
  const to = String(input.to || "").trim();
  if (!to.includes("@")) {
    throw failure("invalid_input", "Valid recipient email address required.");
  }
  const subject = String(input.subject || "");
  const template = String(input.template || "default");
  const from = ctx?.connections?.mail?.from || "no-reply@blok.local";
  // The caller's own body (render/template@1 writes one); the template's name only when it gives none.
  const text = input.text || undefined;
  const html = input.html || (text ? undefined : `<html><body><h1>${escapeHtml(subject)}</h1><p>Template: ${escapeHtml(template)}</p></body></html>`);
  const replyTo = input.replyTo || undefined;

  const apiKey = ctx?.connections?.mail?.apiKey;
  if (apiKey && "{{ADAPTER}}" === "resend") {
    const headers = { authorization: `Bearer ${apiKey}`, "content-type": "application/json" };
    // Resend sends one key once in 24 h, so a step that runs again after a crash mails nobody twice.
    const key = input.idempotencyKey || ctx?.stepKey;
    if (key) headers["idempotency-key"] = String(key).slice(0, 256);
    const base = String(ctx.connections.mail.baseUrl || "https://api.resend.com").replace(/\/+$/, "");
    const request = {
      method: "POST",
      headers,
      body: JSON.stringify({ from, to: [to], subject, html, text, reply_to: replyTo }),
      signal: AbortSignal.timeout(8000),
    };
    const res = await fetch(`${base}/emails`, request).catch((e) => {
      throw failure("upstream_unavailable", `Resend did not answer (${e.cause?.code ?? e.name})`);
    });
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw refused(res, body ?? {});
    return { messageId: body.id || `msg_${randomUUID().slice(0, 12)}` };
  }

  if ("{{ADAPTER}}" === "smtp" && ctx?.connections?.mail?.host) {
    // SMTP takes no idempotency key and has no way to ask, so a step that started before (a crash, a
    // timeout) sends nothing more: a person decides, and nobody is mailed twice.
    if ((ctx.stepStarts ?? 1) > 1) {
      throw failure("maybe_sent", "This mail may have been sent before the step was interrupted; SMTP cannot tell, so it was not sent again.");
    }
    if (!ctx.connections.mail.from) {
      throw failure("mail_not_configured", "The mail connection needs a from address to send over SMTP.");
    }
    const { mailbox, sendMail, serverOf } = await import("./smtp.mjs");
    const sender = mailbox(ctx.connections.mail.from);
    const messageId = `<${randomUUID()}@${sender.address.split("@")[1]}>`;
    const mail = { from: sender, to: mailbox(to), replyTo: replyTo && mailbox(replyTo), subject, text, html, messageId };
    await sendMail(serverOf(ctx.connections.mail), { ...mail, date: new Date(ctx.now ?? Date.now()) });
    return { messageId };
  }

  const mode = process.env.BLOK_MODE;
  if (mode === "serve") {
    const field = "{{ADAPTER}}" === "smtp" ? "host" : "apiKey";
    throw failure("mail_not_configured", `@blok/mail has no ${field} in its mail connection: set it (blokctl connection add) so mail is sent.`);
  }
  const messageId = `msg_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  if (mode === "test") return { messageId };
  const outboxDir = resolve(PROJECT_ROOT, ".blok/mail-outbox");
  mkdirSync(outboxDir, { recursive: true });
  const line = (value) => String(value).replace(/[\r\n]+/g, " ");
  const reply = replyTo ? `Reply-To: ${line(replyTo)}\r\n` : "";
  const [type, content] = html ? ["html", html] : ["plain", text];
  const eml = `Message-ID: <${messageId}@blok.local>\r\nFrom: ${line(from)}\r\nTo: ${line(to)}\r\n${reply}Subject: ${line(subject)}\r\nContent-Type: text/${type}; charset=utf-8\r\n\r\n${content}\r\n`;
  writeFileSync(resolve(outboxDir, `${messageId}.eml`), eml, "utf8");
  return { messageId };
}
