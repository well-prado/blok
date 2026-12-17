// GitHub webhooks: the HMAC check, and the push that deploys.

const encode = (text: string) => new TextEncoder().encode(text);

/** HMAC-SHA256 of the raw body against `X-Hub-Signature-256` (`sha256=<hex>`), compared in constant time. */
export async function verifySignature(
  secret: string,
  body: string | Uint8Array,
  header: string | null | undefined,
): Promise<boolean> {
  if (!secret || !header?.startsWith("sha256=")) return false;
  const key = await crypto.subtle.importKey("raw", encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const mac = await crypto.subtle.sign("HMAC", key, typeof body === "string" ? encode(body) : body);
  const want = Buffer.from(mac).toString("hex");
  const given = header.slice("sha256=".length).toLowerCase();
  if (given.length !== want.length) return false;
  let diff = 0;
  for (let i = 0; i < want.length; i++) diff |= want.charCodeAt(i) ^ given.charCodeAt(i);
  return diff === 0;
}

export interface Push {
  repo: string;
  branch: string;
  sha: string;
  message: string;
  pusher: string;
}

/** A branch push to deploy, or null: a tag, a deleted branch, or a head commit marked `[skip ci]`. */
export function parsePush(event: any): Push | null {
  const ref: string = typeof event?.ref === "string" ? event.ref : "";
  if (!ref.startsWith("refs/heads/") || event.deleted) return null;
  const message: string = event.head_commit?.message ?? "";
  if (/\[(skip ci|ci skip)\]/i.test(message)) return null;
  const repo = event.repository?.full_name;
  if (typeof repo !== "string" || typeof event.after !== "string") return null;
  return { repo, branch: ref.slice("refs/heads/".length), sha: event.after, message, pusher: event.pusher?.name ?? "" };
}
