import { afterEach, describe, expect, test } from "bun:test";
import { buildManifest, convertManifestCode, manifestFormAction } from "../../lib/github/manifest";
import { json, mockFetch, restore } from "./fetch-mock";

afterEach(restore);

describe("manifest", () => {
  test("buildManifest points GitHub at the control plane, private, with the four permissions", () => {
    const m = buildManifest({ publicUrl: "https://cloud.example.com/", name: "BLOK Cloud" });
    expect(m.url).toBe("https://cloud.example.com");
    expect(m.hook_attributes.url).toBe("https://cloud.example.com/v1/github/webhook");
    expect(m.redirect_url).toBe("https://cloud.example.com/v1/github/callback");
    expect(m.setup_url.startsWith("https://cloud.example.com/")).toBe(true);
    expect(m.public).toBe(false);
    expect(m.default_permissions).toEqual({ contents: "read", metadata: "read", pull_requests: "read", statuses: "write" });
    expect(m.default_events).toEqual(["push", "pull_request"]);
  });

  test("manifestFormAction carries the state, encoded", () => {
    expect(manifestFormAction("a b&c")).toBe("https://github.com/settings/apps/new?state=a%20b%26c");
  });

  test("convertManifestCode posts the code without a token and keeps only what the control plane stores", async () => {
    const calls = mockFetch(() =>
      json({ id: 7, slug: "blok-cloud", client_id: "Iv1.x", client_secret: "cs", pem: "PEM", webhook_secret: "wh", owner: {} }, 201),
    );
    const app = await convertManifestCode("abc123");
    expect(calls[0].url).toBe("https://api.github.com/app-manifests/abc123/conversions");
    expect(calls[0].method).toBe("POST");
    expect(calls[0].headers.Authorization).toBeUndefined();
    expect(app).toEqual({ id: 7, slug: "blok-cloud", client_id: "Iv1.x", pem: "PEM", webhook_secret: "wh" });
  });

  test("an expired code is an error with GitHub's status", async () => {
    mockFetch(() => json({ message: "Not Found" }, 404));
    await expect(convertManifestCode("old")).rejects.toMatchObject({ status: 404 });
  });
});
