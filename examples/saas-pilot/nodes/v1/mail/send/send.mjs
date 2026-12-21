// Official @blok/mail transactional sender (adapter: resend).
// Sends via Resend API when `ctx.connections.mail.apiKey` is bound; otherwise, in dev, writes
// `.eml` outbox files under `.blok/mail-outbox/` for inspection. Under `blokctl serve` (BLOK_MODE
// "serve") a missing apiKey fails with `mail_not_configured`, so production mail never vanishes
// into a file; under `blokctl test` (BLOK_MODE "test") nothing is written to the project.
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
  const html = `<html><body><h1>${escapeHtml(subject)}</h1><p>Template: ${escapeHtml(template)}</p></body></html>`;

  const apiKey = ctx?.connections?.mail?.apiKey;
  if (apiKey && "resend" === "resend") {
    const res = await fetch("https://api.resend.com/emails", {
      method: "POST",
      headers: { authorization: `Bearer ${apiKey}`, "content-type": "application/json" },
      body: JSON.stringify({ from, to: [to], subject, html }),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      throw new Error(`Resend API returned HTTP ${res.status}`);
    }
    const body = await res.json();
    return { messageId: body.id || `msg_${randomUUID().slice(0, 12)}` };
  }

  const mode = process.env.BLOK_MODE;
  if (mode === "serve") {
    const err = new Error("@blok/mail has no apiKey in its `mail` connection: set it (blokctl connection add) so mail is sent.");
    err.code = "mail_not_configured";
    throw err;
  }
  const messageId = `msg_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  if (mode === "test") return { messageId };
  const outboxDir = resolve(PROJECT_ROOT, ".blok/mail-outbox");
  mkdirSync(outboxDir, { recursive: true });
  const eml = `Message-ID: <${messageId}@blok.local>\r\nFrom: ${from}\r\nTo: ${to}\r\nSubject: ${subject}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n${html}\r\n`;
  writeFileSync(resolve(outboxDir, `${messageId}.eml`), eml, "utf8");
  return { messageId };
}
