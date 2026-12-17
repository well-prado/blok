import { afterEach, describe, expect, test } from "bun:test";
import {
  downloadTarball,
  getRef,
  githubReader,
  listRepos,
  readFile,
  setStatus,
  tarballUrl,
  tree,
} from "../../lib/github/repos";
import { json, mockFetch, restore } from "./fetch-mock";

afterEach(restore);

const repo = (i: number) => ({
  id: i,
  name: `r${i}`,
  full_name: `o/r${i}`,
  default_branch: "main",
  pushed_at: "2026-12-01T00:00:00Z",
  private: true,
});

describe("repos", () => {
  test("listRepos pages through the installation and keeps four fields", async () => {
    const calls = mockFetch((c) => {
      const page = Number(new URL(c.url).searchParams.get("page"));
      const ids = page === 1 ? Array.from({ length: 100 }, (_, i) => i) : [100, 101];
      return json({ total_count: 102, repositories: ids.map(repo) });
    });
    const list = await listRepos("ghs_x");
    expect(list.length).toBe(102);
    expect(list[101]).toEqual({ name: "r101", full_name: "o/r101", default_branch: "main", pushed_at: "2026-12-01T00:00:00Z" });
    expect(calls.length).toBe(2);
    expect(calls[0].url).toBe("https://api.github.com/installation/repositories?per_page=100&page=1");
    expect(calls[0].headers.Authorization).toBe("Bearer ghs_x");
  });

  test("getRef answers the branch's sha and message", async () => {
    const calls = mockFetch(() => json({ sha: "abc", commit: { message: "feat: x" } }));
    expect(await getRef("o/r", "feature/a b", "t")).toEqual({ sha: "abc", message: "feat: x" });
    expect(calls[0].url).toBe("https://api.github.com/repos/o/r/commits/feature/a%20b");
  });

  test("readFile reads raw text, and null for a missing file", async () => {
    const calls = mockFetch((c) =>
      c.url.includes("missing") ? json({ message: "Not Found" }, 404) : new Response('{"name":"gateway"}'),
    );
    expect(await readFile("o/r", "abc", "gateway/blok.json", "t")).toBe('{"name":"gateway"}');
    expect(calls[0].url).toBe("https://api.github.com/repos/o/r/contents/gateway/blok.json?ref=abc");
    expect(calls[0].headers.Accept).toBe("application/vnd.github.raw+json");
    expect(await readFile("o/r", "abc", "missing.json", "t")).toBeNull();
  });

  test("readFile throws on other errors", async () => {
    mockFetch(() => json({ message: "Bad credentials" }, 401));
    await expect(readFile("o/r", "abc", "a", "t")).rejects.toMatchObject({ status: 401 });
  });

  test("tree lists only files, recursively, and flags a truncated tree", async () => {
    const calls = mockFetch(() =>
      json({
        truncated: true,
        tree: [
          { path: "gateway", type: "tree" },
          { path: "gateway/blok.json", type: "blob" },
          { path: "sub", type: "commit" },
        ],
      }),
    );
    expect(await tree("o/r", "abc", "t")).toEqual({ files: ["gateway/blok.json"], truncated: true });
    expect(calls[0].url).toBe("https://api.github.com/repos/o/r/git/trees/abc?recursive=1");
  });

  test("githubReader serves the tree and reads files at the sha", async () => {
    mockFetch((c) =>
      c.url.includes("/git/trees/") ? json({ truncated: false, tree: [{ path: "blok.json", type: "blob" }] }) : new Response("{}"),
    );
    const reader = await githubReader("o/r", "abc", "t");
    expect(reader.tree()).toEqual(["blok.json"]);
    expect(reader.truncated).toBe(false);
    expect(await reader.read("blok.json")).toBe("{}");
  });

  test("downloadTarball follows the redirect to codeload without sending the token there", async () => {
    const bytes = new Uint8Array([0x1f, 0x8b, 8, 0]);
    const calls = mockFetch((c) =>
      c.url.startsWith("https://api.github.com/")
        ? new Response(null, { status: 302, headers: { Location: "https://codeload.github.com/o/r/legacy.tar.gz/abc?token=short" } })
        : new Response(bytes),
    );
    expect(tarballUrl("o/r", "abc")).toBe("https://api.github.com/repos/o/r/tarball/abc");
    expect(await downloadTarball("o/r", "abc", "ghs_x")).toEqual(bytes);
    expect(calls[0].redirect).toBe("manual");
    expect(calls[0].headers.Authorization).toBe("Bearer ghs_x");
    expect(calls[1].url).toBe("https://codeload.github.com/o/r/legacy.tar.gz/abc?token=short");
    expect(calls[1].headers.Authorization).toBeUndefined();
  });

  test("downloadTarball throws when GitHub refuses", async () => {
    mockFetch(() => new Response("nope", { status: 404 }));
    await expect(downloadTarball("o/r", "abc", "t")).rejects.toMatchObject({ status: 404 });
  });

  test("setStatus posts the deploy's commit status, description cut to 140", async () => {
    const calls = mockFetch(() => json({ id: 1 }, 201));
    await setStatus("o/r", "abc", "pending", "x".repeat(200), "https://cloud.example.com/d/1", "t");
    expect(calls[0].url).toBe("https://api.github.com/repos/o/r/statuses/abc");
    expect(calls[0].method).toBe("POST");
    const body = JSON.parse(calls[0].body ?? "{}");
    expect(body).toEqual({ state: "pending", description: "x".repeat(140), target_url: "https://cloud.example.com/d/1", context: "blok-cloud" });
  });

  test("a repository name that is not owner/name is refused before any call", async () => {
    const calls = mockFetch(() => json({}));
    await expect(getRef("../../user", "main", "t")).rejects.toMatchObject({ status: 400 });
    await expect(readFile("o/..", "abc", "a", "t")).rejects.toMatchObject({ status: 400 });
    expect(calls.length).toBe(0);
  });
});
