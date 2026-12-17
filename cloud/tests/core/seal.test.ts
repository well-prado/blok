import { expect, test } from "bun:test";
import { loadKey, seal, unseal } from "../../lib/seal.ts";

const conn = { key: Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64") };

test("a sealed value round-trips and never shows the plaintext", async () => {
  const key = await loadKey(conn);
  const sealed = await seal(key, "sk_live_secret ✓");
  expect(sealed).toMatch(/^v1:[A-Za-z0-9+/=]+:[A-Za-z0-9+/=]+$/);
  expect(sealed).not.toContain("sk_live_secret");
  expect(await unseal(key, sealed)).toBe("sk_live_secret ✓");
  expect(await seal(key, "x")).not.toBe(await seal(key, "x"));
});

test("a tampered value, another key or a bad root key is refused", async () => {
  const key = await loadKey(conn);
  const [v, iv, ct] = (await seal(key, "hello")).split(":");
  const flipped = Buffer.from(ct, "base64");
  flipped[0] ^= 1;
  await expect(unseal(key, `${v}:${iv}:${flipped.toString("base64")}`)).rejects.toMatchObject({ code: "unseal_failed" });
  await expect(unseal(key, "v0:a:b")).rejects.toMatchObject({ code: "unseal_failed" });

  const other = await loadKey({ key: Buffer.alloc(32, 7).toString("base64") });
  await expect(unseal(other, `${v}:${iv}:${ct}`)).rejects.toMatchObject({ code: "unseal_failed" });
  expect(() => loadKey({ key: Buffer.alloc(16).toString("base64") })).toThrow();
  expect(() => loadKey(undefined)).toThrow();
});
