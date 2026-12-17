// Secrets at rest (panel-v1.md §2): AES-256-GCM through WebCrypto, sealed as
// `v1:<iv b64>:<ciphertext b64>` (the ciphertext carries GCM's 16-byte tag).
// The root key is the connection `root-key`, field `key`: base64 of 32 bytes.

const keys = new Map<string, Promise<CryptoKey>>();

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

/** Imports the root key from the `root-key` connection; cached per key, safe to share. */
export function loadKey(conn: { key?: string } | undefined): Promise<CryptoKey> {
  const b64 = conn?.key ?? "";
  let key = keys.get(b64);
  if (!key) {
    const raw = Buffer.from(b64, "base64");
    if (raw.length !== 32) fail("root_key_invalid", "The root-key connection's `key` must be base64 of 32 bytes.");
    key = crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
    keys.set(b64, key);
  }
  return key;
}

export async function seal(key: CryptoKey, plaintext: string): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, key, new TextEncoder().encode(plaintext));
  return `v1:${Buffer.from(iv).toString("base64")}:${Buffer.from(ct).toString("base64")}`;
}

export async function unseal(key: CryptoKey, sealed: string): Promise<string> {
  const [v, iv, ct] = String(sealed).split(":");
  if (v !== "v1" || !iv || !ct) fail("unseal_failed", "Not a v1 sealed value.");
  try {
    const pt = await crypto.subtle.decrypt(
      { name: "AES-GCM", iv: Buffer.from(iv, "base64") },
      key,
      Buffer.from(ct, "base64"),
    );
    return new TextDecoder().decode(pt);
  } catch {
    return fail("unseal_failed", "The sealed value was tampered with or sealed under another key.");
  }
}
