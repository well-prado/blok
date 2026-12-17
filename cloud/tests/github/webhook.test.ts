import { describe, expect, test } from "bun:test";
import { parsePush, verifySignature } from "../../lib/github/webhook";

// GitHub's own example ("Validating webhook deliveries").
const SECRET = "It's a Secret to Everybody";
const BODY = "Hello, World!";
const SIG = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

describe("verifySignature", () => {
  test("accepts GitHub's documented example, as text or bytes", async () => {
    expect(await verifySignature(SECRET, BODY, SIG)).toBe(true);
    expect(await verifySignature(SECRET, new TextEncoder().encode(BODY), SIG.toUpperCase().replace("SHA256=", "sha256="))).toBe(true);
  });

  test("refuses a wrong body, secret, prefix, length or a missing header", async () => {
    expect(await verifySignature(SECRET, `${BODY} `, SIG)).toBe(false);
    expect(await verifySignature("other", BODY, SIG)).toBe(false);
    expect(await verifySignature(SECRET, BODY, SIG.replace("sha256=", "sha1="))).toBe(false);
    expect(await verifySignature(SECRET, BODY, SIG.slice(0, -2))).toBe(false);
    expect(await verifySignature(SECRET, BODY, null)).toBe(false);
    expect(await verifySignature("", BODY, SIG)).toBe(false);
  });
});

const push = (over: Record<string, unknown> = {}) => ({
  ref: "refs/heads/main",
  after: "abc123",
  deleted: false,
  repository: { full_name: "well-prado/HybridPay" },
  pusher: { name: "well-prado" },
  head_commit: { message: "feat: checkout" },
  ...over,
});

describe("parsePush", () => {
  test("a branch push", () => {
    expect(parsePush(push({ ref: "refs/heads/feature/x" }))).toEqual({
      repo: "well-prado/HybridPay",
      branch: "feature/x",
      sha: "abc123",
      message: "feat: checkout",
      pusher: "well-prado",
    });
  });

  test("ignores tags, deleted branches and [skip ci]", () => {
    expect(parsePush(push({ ref: "refs/tags/v1.0.0" }))).toBeNull();
    expect(parsePush(push({ deleted: true, after: "0000000000000000000000000000000000000000", head_commit: null }))).toBeNull();
    expect(parsePush(push({ head_commit: { message: "docs: typo [skip ci]" } }))).toBeNull();
    expect(parsePush(push({ head_commit: { message: "docs: typo [CI SKIP]" } }))).toBeNull();
  });

  test("ignores a payload that is not a push", () => {
    expect(parsePush({ zen: "Keep it logically awesome." })).toBeNull();
    expect(parsePush(null)).toBeNull();
  });
});
