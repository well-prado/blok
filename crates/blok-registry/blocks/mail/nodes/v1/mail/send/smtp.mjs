// A small SMTP client (RFC 5321) for @blok/mail, on Node's own `net` and `tls`: one mail per connection.
// TLS from the first byte with `secure: "true"` (port 465), else STARTTLS when the server offers it
// (port 587). The login never travels in clear text: without TLS it goes to a loopback server only.
// Errors quote the server's reply, never the login. Once the body went out, a failure says that the mail
// may have been sent: SMTP has no way to ask. Each error's `code` is one of `mail/send-template@2`:
// `maybe_sent` is that case, and every other one means that nothing was sent.
import { connect as tcpConnect, isIP } from "node:net";
import { hostname } from "node:os";
import { connect as tlsConnect } from "node:tls";

const TIMEOUT_MS = 20_000;
const MAYBE = "; the mail may have been sent";

const failure = (code, message) => Object.assign(new Error(message), { code });
const invalid = (message) => failure("invalid_input", message);
const down = (message) => failure("upstream_unavailable", message);
const oneLine = (value) => String(value).replace(/[\r\n]+/g, " ").trim();
const base64 = (text) => Buffer.from(String(text), "utf8").toString("base64");
const isLoopback = (host) => host === "localhost" || host === "::1" || (isIP(host) === 4 && host.startsWith("127."));

// `ana@x.com` or `Ana <ana@x.com>`: the address alone goes in the envelope.
export function mailbox(value) {
  const text = oneLine(value);
  const named = /^(.*)<([^<>]*)>$/.exec(text);
  const address = (named ? named[2] : text).trim();
  if (!/^[\x21-\x7e]+@[\x21-\x7e]+$/.test(address) || /[<>,;:\\"()[\]]/.test(address)) {
    throw invalid(`"${text}" is not one email address.`);
  }
  return { address, name: named ? named[1].trim().replace(/^"(.*)"$/, "$1") : "" };
}

// A header's text: as it is in plain ASCII, else encoded words (RFC 2047) of whole characters.
export function headerText(value) {
  const text = oneLine(value);
  if (/^[\x20-\x7e]*$/.test(text) && !text.includes("=?")) return text;
  const words = [""];
  for (const char of text) {
    if (Buffer.byteLength(words.at(-1) + char) > 45) words.push("");
    words[words.length - 1] += char;
  }
  return words.map((word) => `=?utf-8?B?${base64(word)}?=`).join("\r\n ");
}

function headerAddress({ address, name }) {
  if (!name) return address;
  const text = headerText(name);
  const quoted = text === name ? `"${name.replace(/(["\\])/g, "\\$1")}"` : text;
  return `${quoted} <${address}>`;
}

// The whole message. Bodies are base64 lines of 76, so no line starts with a dot or is too long.
export function message(mail) {
  const part = (type, body) =>
    `Content-Type: text/${type}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n${base64(body).replace(/(.{76})(?=.)/g, "$1\r\n")}\r\n`;
  const headers = [
    `From: ${headerAddress(mail.from)}`,
    `To: ${headerAddress(mail.to)}`,
    ...(mail.replyTo ? [`Reply-To: ${headerAddress(mail.replyTo)}`] : []),
    `Subject: ${headerText(mail.subject)}`,
    `Date: ${mail.date.toUTCString().replace("GMT", "+0000")}`,
    `Message-ID: ${mail.messageId}`,
    "MIME-Version: 1.0",
  ];
  if (!mail.text || !mail.html) {
    return `${headers.join("\r\n")}\r\n${mail.html ? part("html", mail.html) : part("plain", mail.text ?? "")}`;
  }
  // "_" is in no base64 text, so the boundary is in no body.
  const boundary = "blok_alternative_part";
  const parts = [part("plain", mail.text), part("html", mail.html)].map((body) => `--${boundary}\r\n${body}`);
  headers.push(`Content-Type: multipart/alternative; boundary="${boundary}"`);
  return `${headers.join("\r\n")}\r\n\r\n${parts.join("")}--${boundary}--\r\n`;
}

// Reads whole replies ("250-..." lines up to "250 ...") from a socket, in order.
function replies(socket) {
  let buffer = "";
  let lines = [];
  let broken = null;
  const ready = [];
  const waiting = [];
  const end = (error) => {
    broken ??= error;
    for (const { reject } of waiting.splice(0)) reject(broken);
  };
  const onData = (chunk) => {
    buffer += chunk.toString("utf8");
    if (buffer.length > 65_536) return end(down("the SMTP server's reply is too long"));
    for (let at = buffer.indexOf("\n"); at >= 0; at = buffer.indexOf("\n")) {
      const line = buffer.slice(0, at).replace(/\r$/, "");
      buffer = buffer.slice(at + 1);
      lines.push(line);
      if (/^\d{3}-/.test(line)) continue;
      const reply = { code: Number(line.slice(0, 3)) || 0, lines };
      lines = [];
      if (waiting.length) waiting.shift().resolve(reply);
      else ready.push(reply);
    }
  };
  const onError = (e) => end(down(`the SMTP connection failed (${e.code ?? e.message})`));
  const onClose = () => end(down("the SMTP server closed the connection"));
  socket.on("data", onData).on("error", onError).on("close", onClose);
  return {
    next: () =>
      ready.length ? Promise.resolve(ready.shift())
      : broken ? Promise.reject(broken)
      : new Promise((resolve, reject) => waiting.push({ resolve, reject })),
    // Text that came before the TLS handshake is not the server's: it must not answer a later command.
    idle: () => !buffer && !lines.length && !ready.length,
    detach: () => socket.off("data", onData).off("error", onError).off("close", onClose),
  };
}

async function command(session, line, accepted, shown = line.split(" ")[0]) {
  if (line) session.socket.write(`${line}\r\n`);
  const reply = await session.replies.next();
  if (!accepted.includes(reply.code)) {
    // A 4xx is a "not now" (a greylist, a full queue); a 5xx stays a no.
    const no = shown === "AUTH" ? "unauthorized" : "provider_rejected";
    const text = oneLine(reply.lines.join(" ")).slice(0, 300);
    throw failure(reply.code >= 500 ? no : "upstream_unavailable", `the SMTP server answered ${text} to ${shown}`);
  }
  return reply;
}

const greet = async (session, name) =>
  (await command(session, `EHLO ${name}`, [250])).lines.slice(1).map((line) => line.slice(4).trim().toUpperCase());

function secured(session, server) {
  return new Promise((resolve, reject) => {
    const options = { host: server.host, servername: isIP(server.host) ? undefined : server.host, ca: server.ca };
    const socket = tlsConnect(session.socket ? { ...options, socket: session.socket } : { ...options, port: server.port });
    session.open = socket;
    const failed = (e) => reject(down(`the SMTP server's TLS failed (${e.code ?? e.message})`));
    socket.once("error", failed).once("secureConnect", () => {
      socket.off("error", failed);
      session.socket = socket;
      session.replies = replies(socket);
      session.tls = true;
      resolve();
    });
  });
}

function plain(session, server) {
  session.socket = session.open = tcpConnect({ host: server.host, port: server.port });
  session.replies = replies(session.socket);
}

async function login(session, server, offers) {
  if (!server.user) return;
  if (!session.tls && !isLoopback(server.host)) {
    throw failure("unauthorized", "the SMTP server offers no TLS, so the login was not sent (secure=true for port 465)");
  }
  const mechanisms = offers.find((offer) => /^AUTH[ =]/.test(offer)) ?? "";
  if (/\bPLAIN\b/.test(mechanisms) || !/\bLOGIN\b/.test(mechanisms)) {
    await command(session, `AUTH PLAIN ${base64(`\0${server.user}\0${server.password}`)}`, [235], "AUTH");
    return;
  }
  await command(session, "AUTH LOGIN", [334], "AUTH");
  await command(session, base64(server.user), [334], "AUTH");
  await command(session, base64(server.password), [235], "AUTH");
}

async function converse(session, server, mail) {
  if (server.secure) await secured(session, server);
  else plain(session, server);
  await command(session, "", [220], "the connection");
  const name = oneLine(hostname()).replace(/[^A-Za-z0-9.-]/g, "-") || "localhost";
  let offers = await greet(session, name);
  if (!session.tls && offers.includes("STARTTLS")) {
    await command(session, "STARTTLS", [220]);
    if (!session.replies.idle()) throw down("the SMTP server sent text before its TLS");
    session.replies.detach();
    await secured(session, server);
    offers = await greet(session, name);
  }
  await login(session, server, offers);
  await command(session, `MAIL FROM:<${mail.from.address}>`, [250]);
  await command(session, `RCPT TO:<${mail.to.address}>`, [250, 251]);
  await command(session, "DATA", [354]);
  session.bodySent = true;
  await command(session, `${message(mail)}.`, [250], "the mail");
  session.socket.write("QUIT\r\n");
}

// The mail's connection, whose fields arrive as text (`blokctl connection add --field`).
export function serverOf(connection) {
  const secure = String(connection.secure ?? "") === "true";
  const port = Number(connection.port || (secure ? 465 : 587));
  if (!Number.isInteger(port) || port < 1 || port > 65_535) {
    throw failure("mail_not_configured", "the mail connection's port is not a port");
  }
  const { user, password, ca } = connection;
  return { host: String(connection.host).trim(), port, secure, user, password: password ?? "", ca };
}

export async function sendMail(server, mail) {
  const session = { socket: null, open: null, replies: null, tls: false, bodySent: false };
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(down("the SMTP server did not answer in time")), TIMEOUT_MS);
  });
  try {
    await Promise.race([converse(session, server, mail), late]);
  } catch (error) {
    // A reply to the body is the server's own no; without one nobody knows.
    if (session.bodySent && !/ answered [45]/.test(error.message)) {
      throw failure("maybe_sent", error.message + MAYBE);
    }
    throw error;
  } finally {
    clearTimeout(timer);
    session.open?.on("error", () => {});
    session.open?.end();
    session.open?.destroySoon?.();
  }
}
