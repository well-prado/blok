// GitHub App auth: the app's RS256 JWT, and the installation tokens it buys.
import { github } from "./api";

const b64url = (bytes: Uint8Array | string) => Buffer.from(bytes).toString("base64url");

function derLength(n: number): number[] {
  if (n < 0x80) return [n];
  const bytes: number[] = [];
  for (; n > 0; n >>= 8) bytes.unshift(n & 0xff);
  return [0x80 | bytes.length, ...bytes];
}

/** Wraps a PKCS#1 RSAPrivateKey in a PKCS#8 PrivateKeyInfo, the only RSA form WebCrypto imports. */
export function pkcs1ToPkcs8(pkcs1: Uint8Array): Uint8Array {
  // version 0, then AlgorithmIdentifier { rsaEncryption (1.2.840.113549.1.1.1), NULL }
  const head = [0x02, 0x01, 0x00, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
  const octet = [0x04, ...derLength(pkcs1.length)];
  const inner = head.length + octet.length + pkcs1.length;
  return new Uint8Array([0x30, ...derLength(inner), ...head, ...octet, ...pkcs1]);
}

async function signingKey(pem: string): Promise<CryptoKey> {
  const der = new Uint8Array(Buffer.from(pem.replace(/-----[^-]+-----|\s/g, ""), "base64"));
  const pkcs8 = pem.includes("BEGIN RSA PRIVATE KEY") ? pkcs1ToPkcs8(der) : der;
  return crypto.subtle.importKey("pkcs8", pkcs8, { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }, false, ["sign"]);
}

/** The app's JWT: `iat` 60 s back (GitHub's clock may lag), `exp` 9 minutes ahead (GitHub caps it at 10). */
export async function appJwt(appId: number | string, pem: string): Promise<string> {
  const now = Math.floor(Date.now() / 1000);
  const head = b64url(JSON.stringify({ alg: "RS256", typ: "JWT" }));
  const body = b64url(JSON.stringify({ iat: now - 60, exp: now + 540, iss: appId }));
  const signed = `${head}.${body}`;
  const sig = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", await signingKey(pem), new TextEncoder().encode(signed));
  return `${signed}.${b64url(new Uint8Array(sig))}`;
}

const tokens = new Map<string, { token: string; expiresAt: number }>();

/** An installation token, reused until 5 minutes before it expires (GitHub gives it an hour). */
export async function installationToken(appId: number | string, pem: string, installationId: number | string): Promise<string> {
  const key = `${appId}:${installationId}`;
  const hit = tokens.get(key);
  if (hit && hit.expiresAt - 5 * 60_000 > Date.now()) return hit.token;
  const res = await github<{ token: string; expires_at: string }>(
    `/app/installations/${encodeURIComponent(String(installationId))}/access_tokens`,
    await appJwt(appId, pem),
    { method: "POST" },
  );
  tokens.set(key, { token: res.token, expiresAt: Date.parse(res.expires_at) });
  return res.token;
}

export interface Installation {
  id: number;
  account: string;
}

export async function listInstallations(appId: number | string, pem: string): Promise<Installation[]> {
  // shortcut: first 100 installations only; v1 has one owner, page when teams land.
  const list = await github<{ id: number; account: { login: string } | null }[]>(
    "/app/installations?per_page=100",
    await appJwt(appId, pem),
  );
  return list.map((i) => ({ id: i.id, account: i.account?.login ?? "" }));
}

export function installUrl(slug: string): string {
  return `https://github.com/apps/${encodeURIComponent(slug)}/installations/new`;
}
