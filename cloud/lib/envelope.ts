// Secrets cross the API inside an envelope, because a durable run journals its request body
// in plain text (panel-v1.md §2). The browser encrypts each secret value with a random
// AES-256-GCM key and wraps that key with the control plane's RSA-OAEP-256 public key:
//   e1.<kid>.<b64url wrapped key>.<b64url iv>.<b64url ciphertext+tag>
// The private key lives in `cloud_keys`, sealed under the root key (lib/seal.ts).
import { seal, unseal } from "./seal.ts";

type Sql = (text: string, params?: unknown[]) => Promise<{ rows: any[] }>;
type Ctx = { sql: Sql };

const RSA = { name: "RSA-OAEP", hash: "SHA-256" } as const;
const privateKeys = new Map<string, Promise<CryptoKey>>();

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

const b64url = (b: ArrayBuffer | Uint8Array) => Buffer.from(b as ArrayBuffer).toString("base64url");
const fromB64url = (s: string) => new Uint8Array(Buffer.from(s, "base64url"));

/** The newest public key, made on first use. */
export async function publicKey(ctx: Ctx, rootKey: CryptoKey): Promise<{ kid: string; jwk: JsonWebKey }> {
  const read = async () => (await ctx.sql("SELECT kid, public_jwk FROM cloud_keys ORDER BY created_at DESC LIMIT 1")).rows[0];
  let row = await read();
  if (!row) {
    const pair = (await crypto.subtle.generateKey(
      { ...RSA, modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]) },
      true,
      ["encrypt", "decrypt", "wrapKey", "unwrapKey"],
    )) as CryptoKeyPair;
    const pub = await crypto.subtle.exportKey("jwk", pair.publicKey);
    const priv = await crypto.subtle.exportKey("jwk", pair.privateKey);
    const kid = `k${Date.now().toString(36)}${crypto.randomUUID().slice(0, 8)}`;
    await ctx.sql(
      "INSERT INTO cloud_keys (kid, public_jwk, private_sealed, created_at) VALUES ($1, $2, $3, $4)",
      [kid, JSON.stringify(publicJwk(pub)), await seal(rootKey, JSON.stringify(priv)), new Date().toISOString()],
    );
    row = await read();
  }
  return { kid: row.kid, jwk: JSON.parse(row.public_jwk) };
}

function publicJwk(jwk: JsonWebKey): JsonWebKey {
  return { kty: jwk.kty, n: jwk.n, e: jwk.e, alg: "RSA-OAEP-256", ext: true, key_ops: ["encrypt", "wrapKey"] };
}

function privateKey(kid: string, ctx: Ctx, rootKey: CryptoKey): Promise<CryptoKey> {
  let key = privateKeys.get(kid);
  if (!key) {
    key = (async () => {
      const { rows } = await ctx.sql("SELECT private_sealed FROM cloud_keys WHERE kid = $1", [kid]);
      if (!rows[0]) fail("envelope_invalid", "The secret was sealed with an unknown key; reload the page.");
      const jwk = JSON.parse(await unseal(rootKey, rows[0].private_sealed));
      return crypto.subtle.importKey("jwk", jwk, RSA, false, ["decrypt", "unwrapKey"]);
    })();
    key.catch(() => privateKeys.delete(kid));
    privateKeys.set(kid, key);
  }
  return key;
}

/** Opens an `e1.` envelope; any other string is returned as is (plain secrets stay accepted). */
export async function openSecret(value: string, ctx: Ctx, rootKey: () => Promise<CryptoKey>): Promise<string> {
  if (!value.startsWith("e1.")) return value;
  const [, kid, wrapped, iv, ct] = value.split(".");
  if (!kid || !wrapped || !iv || !ct) fail("envelope_invalid", "A secret envelope is malformed.");
  try {
    const priv = await privateKey(kid, ctx, await rootKey());
    const aes = await crypto.subtle.unwrapKey("raw", fromB64url(wrapped), priv, RSA, "AES-GCM", false, ["decrypt"]);
    const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: fromB64url(iv) }, aes, fromB64url(ct));
    return new TextDecoder().decode(pt);
  } catch (err: any) {
    if (err?.code) throw err;
    return fail("envelope_invalid", "A secret envelope could not be opened.");
  }
}

/** What the panel does in the browser; used by tests and by clients written in TypeScript. */
export async function envelope(value: string, kid: string, jwk: JsonWebKey): Promise<string> {
  const pub = await crypto.subtle.importKey("jwk", jwk, RSA, false, ["wrapKey"]);
  const aes = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt"]);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aes, new TextEncoder().encode(value));
  const wrapped = await crypto.subtle.wrapKey("raw", aes, pub, RSA);
  return `e1.${kid}.${b64url(wrapped)}.${b64url(iv)}.${b64url(ct)}`;
}
