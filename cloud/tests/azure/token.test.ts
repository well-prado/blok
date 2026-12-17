import { afterEach, expect, spyOn, test } from "bun:test";
import { armToken, clearTokenCache } from "../../lib/azure/token.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
  clearTokenCache();
});

function identityFetch(expiresInSec: number) {
  const seen: { url: URL; header: string | null }[] = [];
  globalThis.fetch = (async (input: string | URL, init: RequestInit = {}) => {
    seen.push({ url: new URL(String(input)), header: new Headers(init.headers).get("X-IDENTITY-HEADER") });
    return Response.json({ access_token: `tok-${seen.length}`, expires_on: String(Math.floor(Date.now() / 1000) + expiresInSec) });
  }) as typeof fetch;
  return seen;
}

test("managed identity: endpoint, header, client_id and resource", async () => {
  process.env.IDENTITY_ENDPOINT = "http://localhost:42356/msi/token";
  process.env.IDENTITY_HEADER = "hdr";
  const seen = identityFetch(3600);
  expect(await armToken({ mode: "identity", client_id: "cid" })).toBe("tok-1");
  const { url, header } = seen[0]!;
  expect(url.origin + url.pathname).toBe("http://localhost:42356/msi/token");
  expect(url.searchParams.get("api-version")).toBe("2019-08-01");
  expect(url.searchParams.get("resource")).toBe("https://management.azure.com/");
  expect(url.searchParams.get("client_id")).toBe("cid");
  expect(header).toBe("hdr");
});

test("a token is cached until 5 minutes before it expires", async () => {
  process.env.IDENTITY_ENDPOINT = "http://localhost:42356/msi/token";
  process.env.IDENTITY_HEADER = "hdr";
  const seen = identityFetch(3600);
  await armToken({ mode: "identity", client_id: "cid" });
  expect(await armToken({ mode: "identity", client_id: "cid" })).toBe("tok-1");
  expect(seen.length).toBe(1);

  clearTokenCache();
  const soon = identityFetch(240); // inside the 5-minute margin
  await armToken({ mode: "identity", client_id: "cid" });
  expect(await armToken({ mode: "identity", client_id: "cid" })).toBe("tok-2");
  expect(soon.length).toBe(2);
});

test("managed identity outside Azure says so", async () => {
  delete process.env.IDENTITY_ENDPOINT;
  await expect(armToken({ mode: "identity" })).rejects.toThrow(/IDENTITY_ENDPOINT/);
});

function fakeProc(stdout: string, stderr = "", code = 0) {
  return { stdout: new Response(stdout).body, stderr: new Response(stderr).body, exited: Promise.resolve(code) } as any;
}

test("cli: az account get-access-token, cached", async () => {
  const expires = Math.floor(Date.now() / 1000) + 3600;
  const spawn = spyOn(Bun, "spawn").mockImplementation(() =>
    fakeProc(JSON.stringify({ accessToken: "cli-tok", expires_on: expires, subscription: "s" })),
  );
  try {
    expect(await armToken({ mode: "cli" })).toBe("cli-tok");
    expect(await armToken({ mode: "cli" })).toBe("cli-tok");
    expect(spawn.mock.calls.length).toBe(1);
    expect(spawn.mock.calls[0]![0]).toEqual([
      "az", "account", "get-access-token", "--resource", "https://management.azure.com/", "-o", "json",
    ]);
  } finally {
    spawn.mockRestore();
  }
});

test("cli: a failing az reports its stderr", async () => {
  const spawn = spyOn(Bun, "spawn").mockImplementation(() => fakeProc("", "Please run 'az login'", 1));
  try {
    await expect(armToken({ mode: "cli" })).rejects.toThrow(/az login/);
  } finally {
    spawn.mockRestore();
  }
});
