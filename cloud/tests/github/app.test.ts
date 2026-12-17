import { afterEach, describe, expect, test } from "bun:test";
import { generateKeyPairSync } from "node:crypto";
import { appJwt, installUrl, installationToken, listInstallations } from "../../lib/github/app";
import { json, mockFetch, restore } from "./fetch-mock";

afterEach(restore);

// GitHub hands out PKCS#1 ("BEGIN RSA PRIVATE KEY"); a PKCS#8 copy of the same key checks the other path.
const pair = generateKeyPairSync("rsa", {
  modulusLength: 2048,
  publicKeyEncoding: { type: "spki", format: "der" },
  privateKeyEncoding: { type: "pkcs1", format: "pem" },
});
const pkcs1Pem = pair.privateKey as unknown as string;

async function verifies(jwt: string): Promise<boolean> {
  const [head, body, sig] = jwt.split(".");
  const key = await crypto.subtle.importKey(
    "spki",
    pair.publicKey as unknown as Uint8Array,
    { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
    false,
    ["verify"],
  );
  return crypto.subtle.verify("RSASSA-PKCS1-v1_5", key, Buffer.from(sig, "base64url"), new TextEncoder().encode(`${head}.${body}`));
}

const claims = (jwt: string) => JSON.parse(Buffer.from(jwt.split(".")[1], "base64url").toString());

describe("appJwt", () => {
  test("signs RS256 with the PKCS#1 key GitHub returns", async () => {
    expect(pkcs1Pem).toContain("BEGIN RSA PRIVATE KEY");
    const jwt = await appJwt(123, pkcs1Pem);
    expect(JSON.parse(Buffer.from(jwt.split(".")[0], "base64url").toString())).toEqual({ alg: "RS256", typ: "JWT" });
    expect(await verifies(jwt)).toBe(true);
    const now = Math.floor(Date.now() / 1000);
    const { iat, exp, iss } = claims(jwt);
    expect(iss).toBe(123);
    expect(Math.abs(iat - (now - 60))).toBeLessThanOrEqual(1);
    expect(Math.abs(exp - (now + 540))).toBeLessThanOrEqual(1);
  });

  test("accepts a PKCS#8 key too", async () => {
    const { createPrivateKey } = await import("node:crypto");
    const pkcs8 = createPrivateKey(pkcs1Pem).export({ type: "pkcs8", format: "pem" }) as string;
    expect(pkcs8).toContain("BEGIN PRIVATE KEY");
    expect(await verifies(await appJwt("Iv1.abc", pkcs8))).toBe(true);
  });
});

describe("installationToken", () => {
  test("buys a token with the app JWT and reuses it while it has more than 5 minutes left", async () => {
    const calls = mockFetch(() => json({ token: "ghs_one", expires_at: new Date(Date.now() + 3600_000).toISOString() }, 201));
    expect(await installationToken(1, pkcs1Pem, 1001)).toBe("ghs_one");
    expect(await installationToken(1, pkcs1Pem, 1001)).toBe("ghs_one");
    expect(calls.length).toBe(1);
    expect(calls[0].url).toBe("https://api.github.com/app/installations/1001/access_tokens");
    expect(calls[0].method).toBe("POST");
    const jwt = calls[0].headers.Authorization.replace("Bearer ", "");
    expect(await verifies(jwt)).toBe(true);
  });

  test("buys a new one when the cached token is within 5 minutes of expiry", async () => {
    let n = 0;
    const calls = mockFetch(() => json({ token: `ghs_${++n}`, expires_at: new Date(Date.now() + 4 * 60_000).toISOString() }, 201));
    expect(await installationToken(1, pkcs1Pem, 1002)).toBe("ghs_1");
    expect(await installationToken(1, pkcs1Pem, 1002)).toBe("ghs_2");
    expect(calls.length).toBe(2);
  });
});

describe("installations", () => {
  test("listInstallations maps id and account login", async () => {
    const calls = mockFetch(() => json([{ id: 9, account: { login: "well-prado" }, app_id: 1 }]));
    expect(await listInstallations(1, pkcs1Pem)).toEqual([{ id: 9, account: "well-prado" }]);
    expect(calls[0].url).toBe("https://api.github.com/app/installations?per_page=100");
    expect(calls[0].headers.Authorization.startsWith("Bearer ey")).toBe(true);
  });

  test("installUrl", () => {
    expect(installUrl("blok-cloud")).toBe("https://github.com/apps/blok-cloud/installations/new");
  });
});
