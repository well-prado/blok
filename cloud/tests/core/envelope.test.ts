import { Database } from "bun:sqlite";
import { expect, test } from "bun:test";
import { envelope, openSecret, publicKey } from "../../lib/envelope.ts";

// ctx.sql over an in-memory SQLite: `$1` placeholders become `?1`.
function fakeCtx() {
  const db = new Database(":memory:");
  db.run("CREATE TABLE cloud_keys (kid TEXT PRIMARY KEY, public_jwk TEXT NOT NULL, private_sealed TEXT NOT NULL, created_at TEXT NOT NULL)");
  return {
    sql: async (text: string, params: unknown[] = []) => ({
      rows: db.query(text.replace(/\$(\d+)/g, "?$1")).all(...(params as any[])) as any[],
    }),
  };
}

const rootKey = () =>
  crypto.subtle.importKey("raw", crypto.getRandomValues(new Uint8Array(32)), "AES-GCM", false, ["encrypt", "decrypt"]);

test("a secret enveloped with the public key opens with the sealed private key", async () => {
  const ctx = fakeCtx();
  const root = await rootKey();
  const { kid, jwk } = await publicKey(ctx, root);
  expect(jwk.d).toBeUndefined();
  expect((await publicKey(ctx, root)).kid).toBe(kid); // made once
  const value = "sk_live_" + "x".repeat(600); // longer than RSA alone could carry
  const sealed = await envelope(value, kid, jwk);
  expect(sealed.startsWith(`e1.${kid}.`)).toBe(true);
  expect(sealed).not.toContain("sk_live_");
  expect(await openSecret(sealed, ctx, async () => root)).toBe(value);
});

test("plain values pass through; tampered or unknown envelopes are refused", async () => {
  const ctx = fakeCtx();
  const root = await rootKey();
  const { kid, jwk } = await publicKey(ctx, root);
  expect(await openSecret("plain", ctx, async () => root)).toBe("plain");
  const sealed = await envelope("secret", kid, jwk);
  const parts = sealed.split(".");
  parts[4] = Buffer.from("tampered!").toString("base64url");
  await expect(openSecret(parts.join("."), ctx, async () => root)).rejects.toMatchObject({ code: "envelope_invalid" });
  await expect(openSecret(sealed.replace(kid, "knope"), ctx, async () => root)).rejects.toMatchObject({ code: "envelope_invalid" });
});
