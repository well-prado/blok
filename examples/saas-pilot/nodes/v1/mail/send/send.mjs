// Official @blok/mail transactional sender (adapter: resend).
// Sends when its `mail` connection is filled: through the Resend API with an `apiKey` (adapter
// resend), through an SMTP server with a `host` (adapter smtp, smtp.mjs beside this file). Otherwise,
// in dev, writes `.eml` outbox files under `.blok/mail-outbox/` for inspection. Under `blokctl serve`
// (BLOK_MODE "serve") an empty connection fails with `mail_not_configured`, so production mail never
// vanishes into a file; under `blokctl test` (BLOK_MODE "test") nothing is written to the project.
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

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

export default async function execute(input, ctx) {
  const to = String(input.to || "").trim();
  if (!to.includes("@")) {
    const err = new Error("Valid recipient email address required.");
    err.code = "invalid_input";
    throw err;
  }
  const subject = String(input.subject || "");
  const template = String(input.template || "default");
  const from = ctx?.connections?.mail?.from || "no-reply@blok.local";
  // The caller's own body (render/template@1 writes one); the template's name only when it gives none.
  const text = input.text || undefined;
  const html = input.html || (text ? undefined : `<html><body><h1>${escapeHtml(subject)}</h1><p>Template: ${escapeHtml(template)}</p></body></html>`);
  const replyTo = input.replyTo || undefined;

  const apiKey = ctx?.connections?.mail?.apiKey;
  if (apiKey && "resend" === "resend") {
    const headers = { authorization: `Bearer ${apiKey}`, "content-type": "application/json" };
    // Resend sends one key once in 24 h, so a step that runs again after a crash mails nobody twice.
    const key = input.idempotencyKey || ctx?.stepKey;
    if (key) headers["idempotency-key"] = String(key).slice(0, 256);
    const base = String(ctx.connections.mail.baseUrl || "https://api.resend.com").replace(/\/+$/, "");
    const res = await fetch(`${base}/emails`, {
      method: "POST",
      headers,
      body: JSON.stringify({ from, to: [to], subject, html, text, reply_to: replyTo }),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      throw new Error(`Resend API returned HTTP ${res.status}`);
    }
    const body = await res.json();
    return { messageId: body.id || `msg_${randomUUID().slice(0, 12)}` };
  }

  if ("resend" === "smtp" && ctx?.connections?.mail?.host) {
    // SMTP takes no idempotency key and has no way to ask, so a step that started before (a crash, a
    // timeout) sends nothing more: a person decides, and nobody is mailed twice.
    if ((ctx.stepStarts ?? 1) > 1) {
      throw new Error("This mail may have been sent before the step was interrupted; SMTP cannot tell, so it was not sent again.");
    }
    if (!ctx.connections.mail.from) throw new Error("The mail connection needs a from address to send over SMTP.");
    const { mailbox, sendMail, serverOf } = await import("./smtp.mjs");
    const sender = mailbox(ctx.connections.mail.from);
    const messageId = `<${randomUUID()}@${sender.address.split("@")[1]}>`;
    const mail = { from: sender, to: mailbox(to), replyTo: replyTo && mailbox(replyTo), subject, text, html, messageId };
    await sendMail(serverOf(ctx.connections.mail), { ...mail, date: new Date(ctx.now ?? Date.now()) });
    return { messageId };
  }

  const mode = process.env.BLOK_MODE;
  if (mode === "serve") {
    const err = new Error(`@blok/mail has no ${"resend" === "smtp" ? "host" : "apiKey"} in its mail connection: set it (blokctl connection add) so mail is sent.`);
    err.code = "mail_not_configured";
    throw err;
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
