import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  contextFiles,
  deletePullToken,
  deleteRepository,
  ensurePullToken,
  getRun,
  packContext,
  readLog,
  scheduleDockerBuild,
  uploadSource,
} from "../../lib/azure/acr.ts";
import { ACR, ARM_TOKEN, json, mockFetch, routes } from "./mock.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

async function project(files: Record<string, string>): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "bc-acr-"));
  for (const [rel, text] of Object.entries(files)) {
    await mkdir(dirname(join(dir, rel)), { recursive: true });
    await writeFile(join(dir, rel), text);
  }
  return dir;
}

// The .dockerignore `blokctl deploy init` writes, plus a negation.
const DOCKERIGNORE = ".git\ntarget\nnode_modules\n.blok/connections.secret.json\n.blok/build\n.blok/vm\n.blok/*.sqlite*\ndeploy\nDockerfile*\n*.md\n!README.md\n";

const sample = () =>
  project({
    ".dockerignore": DOCKERIGNORE,
    Dockerfile: "FROM scratch\n",
    "Dockerfile.lambda": "FROM scratch\n",
    "blok.json": "{}",
    "README.md": "keep",
    "NOTES.md": "drop",
    "deploy/cloudrun/service.yaml": "x",
    "nodes/v1/deploy/deploy.mjs": "nested deploy folder stays",
    "node_modules/a/index.js": "x",
    "nodes/v1/x/node_modules/b.js": "x",
    ".git/HEAD": "x",
    ".blok/dev.sqlite": "x",
    ".blok/connections.secret.json": "{}",
    "target/release/blokctl": "x",
    "nodes/v1/anticipations/target/target.ts": "a node named target stays",
    "workflows/v1/a/a.json": "{}",
  });

test("contextFiles honours .dockerignore the way Docker does and keeps the Dockerfile", async () => {
  expect(await contextFiles(await sample())).toEqual([
    ".dockerignore",
    "Dockerfile",
    "README.md",
    "blok.json",
    "nodes/v1/anticipations/target/target.ts",
    "nodes/v1/deploy/deploy.mjs",
    "workflows/v1/a/a.json",
  ]);
});

test("packContext makes a tar.gz of exactly those files", async () => {
  const dir = await sample();
  const bytes = await packContext(dir);
  expect([bytes[0], bytes[1]]).toEqual([0x1f, 0x8b]); // gzip
  const tarFile = join(dir, "..", `${dir.split("/").pop()}.tgz`);
  await Bun.write(tarFile, bytes);
  const list = Bun.spawnSync(["tar", "-tzf", tarFile]).stdout.toString().trim().split("\n").sort();
  expect(list).toEqual(await contextFiles(dir));
});

test("packContext writes no xattr headers (ACR cannot download a context that has them)", async () => {
  const dir = await sample();
  try {
    Bun.spawnSync(["xattr", "-w", "com.apple.provenance", "x", join(dir, "blok.json")]); // macOS only
  } catch {}
  const tar = Bun.gunzipSync(await packContext(dir));
  expect(new TextDecoder().decode(tar)).not.toContain("xattr");
});

test("uploadSource PUTs the bytes to the SAS URL without the ARM token", async () => {
  const { calls } = mockFetch(
    routes({
      "POST /listBuildSourceUploadUrl": json({ uploadUrl: "https://blob.test/src.tgz?sig=sas-marker", relativePath: "source/1/src.tgz" }),
      "PUT https://blob.test/": new Response(null, { status: 201 }),
    }),
  );
  expect(await uploadSource(new Uint8Array([1, 2, 3]))).toBe("source/1/src.tgz");
  expect(calls[0]!.path).toBe(`${ACR}/listBuildSourceUploadUrl`);
  const put = calls[1]!;
  expect(put.headers.get("x-ms-blob-type")).toBe("BlockBlob");
  expect(put.headers.get("authorization")).toBeNull();
  expect(put.body).toEqual(new Uint8Array([1, 2, 3]));
});

test("scheduleDockerBuild sends a linux/amd64 DockerBuildRequest that pushes", async () => {
  const { calls } = mockFetch(routes({ "POST /scheduleRun": json({ properties: { runId: "cj1", status: "Queued" } }) }));
  const runId = await scheduleDockerBuild({
    relativePath: "source/1/src.tgz",
    image: "apps/shop:d3",
    buildArgs: { BLOKCTL_IMAGE: "crblokcloudcus.azurecr.io/blokctl:3" },
  });
  expect(runId).toBe("cj1");
  expect(calls[0]!.body).toEqual({
    type: "DockerBuildRequest",
    imageNames: ["apps/shop:d3"],
    isPushEnabled: true,
    noCache: false,
    dockerFilePath: "Dockerfile",
    arguments: [{ name: "BLOKCTL_IMAGE", value: "crblokcloudcus.azurecr.io/blokctl:3", isSecret: false }],
    platform: { os: "linux", architecture: "amd64" },
    sourceLocation: "source/1/src.tgz",
    timeout: 3600,
    agentConfiguration: { cpu: 2 },
  });
});

test("getRun gives status, digest image and timings", async () => {
  mockFetch(
    routes({
      "GET /runs/cj1": json({
        properties: {
          status: "Succeeded",
          createTime: "2026-12-17T01:43:33Z",
          startTime: "2026-12-17T01:43:34Z",
          finishTime: "2026-12-17T01:44:45Z",
          runErrorMessage: null,
          outputImages: [{ registry: "crblokcloudcus.azurecr.io", repository: "apps/shop", tag: "d3", digest: "sha256:abc" }],
        },
      }),
    }),
  );
  expect(await getRun("cj1")).toEqual({
    runId: "cj1",
    status: "Succeeded",
    done: true,
    image: "crblokcloudcus.azurecr.io/apps/shop@sha256:abc",
    digest: "sha256:abc",
    createdAt: "2026-12-17T01:43:33Z",
    startedAt: "2026-12-17T01:43:34Z",
    finishedAt: "2026-12-17T01:44:45Z",
    error: undefined,
  });
});

test("readLog reads from a byte offset and waits when nothing is new", async () => {
  const { calls } = mockFetch(
    routes({
      "GET https://logs.test/": [new Response("step 2\n", { status: 206 }), new Response("", { status: 416 })],
    }),
  );
  expect(await readLog("https://logs.test/run.log?sig=x", 10)).toEqual({ text: "step 2\n", nextByte: 17 });
  expect(calls[0]!.headers.get("range")).toBe("bytes=10-");
  expect(await readLog("https://logs.test/run.log?sig=x", 17)).toEqual({ text: "", nextByte: 17 });
});

test("ensurePullToken: a scope map on apps/<app> content/read, its token, a new password1", async () => {
  const { calls } = mockFetch(
    routes({
      "PUT /scopeMaps/shop-pull": json({ id: `${ACR}/scopeMaps/shop-pull` }),
      "PUT /tokens/shop-pull": json({ id: `${ACR}/tokens/shop-pull` }),
      "POST /generateCredentials": json({ username: "shop-pull", passwords: [{ name: "password1", value: "pw-marker" }] }),
    }),
  );
  expect(await ensurePullToken("shop")).toEqual({ username: "shop-pull", password: "pw-marker" });
  expect(calls[0]!.body.properties.actions).toEqual(["repositories/apps/shop/content/read"]);
  expect(calls[1]!.body.properties).toEqual({ scopeMapId: `${ACR}/scopeMaps/shop-pull`, status: "enabled" });
  expect(calls[2]!.body.tokenId).toBe(`${ACR}/tokens/shop-pull`);
  expect(calls[2]!.body.name).toBe("password1");
  expect(Date.parse(calls[2]!.body.expiry)).toBeGreaterThan(Date.now());
});

test("deletePullToken deletes the token, then the scope map; missing is fine", async () => {
  const { calls } = mockFetch(
    routes({
      "DELETE /tokens/shop-pull": json(null, 200),
      "DELETE /scopeMaps/shop-pull": json({ error: { code: "ResourceNotFound" } }, 404),
    }),
  );
  await deletePullToken("shop");
  expect(calls.map((c) => c.path.split("/").slice(-2).join("/"))).toEqual(["tokens/shop-pull", "scopeMaps/shop-pull"]);
});

test("deleteRepository exchanges the ARM token for a repository-scoped one", async () => {
  const { calls } = mockFetch(
    routes({
      "POST /oauth2/exchange": json({ refresh_token: "refresh-marker" }),
      "POST /oauth2/token": json({ access_token: "acr-marker" }),
      "DELETE /acr/v1/apps/shop": new Response(null, { status: 202 }),
    }),
  );
  await deleteRepository("shop");
  expect(calls[0]!.body).toEqual({ grant_type: "access_token", service: "crblokcloudcus.azurecr.io", access_token: ARM_TOKEN });
  expect(calls[1]!.body.scope).toBe("repository:apps/shop:delete");
  expect(calls[2]!.headers.get("authorization")).toBe("Bearer acr-marker");
});

test("names that could reach another ARM path are refused", async () => {
  mockFetch(() => json({}));
  await expect(ensurePullToken("../x")).rejects.toThrow(/not a valid resource name/);
  await expect(getRun("a/b")).rejects.toThrow(/not a valid resource name/);
});
