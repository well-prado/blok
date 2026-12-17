// Builds in ACR Tasks without Docker: pack the context with `tar`, upload it, schedule a
// DockerBuildRequest, follow the run and its log; plus one pull-only token per app.

import { readdir } from "node:fs/promises";
import { join } from "node:path";
import { API, AZURE, armRequest, assertName, bearer, groupPath } from "./arm.ts";

const registry = (): string =>
  `${groupPath(AZURE.coreGroup)}/providers/Microsoft.ContainerRegistry/registries/${AZURE.acr}`;

/** Folders never sent to the build, at any depth: walking them is what made `az acr build` take 24 min. */
const SKIP_DIRS = new Set([".git", "node_modules", ".blok"]);
/** Rust's build output, at the project's top only: a node may be named `target` (nodes/v1/x/target/). */
const SKIP_TOP = new Set(["target"]);
/** shortcut: a pull password lives a year and every deploy makes a new one; rotate on a timer if apps go a year without a deploy. */
const PULL_PASSWORD_DAYS = 365;

interface Rule {
  negate: boolean;
  glob: InstanceType<typeof Bun.Glob>;
}

function dockerignoreRules(text: string): Rule[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith("#"))
    .map((line) => {
      const negate = line.startsWith("!");
      const pattern = (negate ? line.slice(1) : line).trim().replace(/^\/+/, "").replace(/^\.\//, "");
      return { negate, glob: new Bun.Glob(pattern) };
    });
}

/** Docker's rule: the last pattern that matches the path, or one of its parent folders, decides. */
export function ignored(rel: string, rules: Rule[]): boolean {
  const parts = rel.split("/");
  let out = false;
  for (const rule of rules) {
    for (let i = 1; i <= parts.length; i++) {
      if (rule.glob.match(parts.slice(0, i).join("/"))) {
        out = !rule.negate;
        break;
      }
    }
  }
  return out;
}

/** The files of `dir` to send, honouring `.dockerignore`; the Dockerfile always goes (ACR reads it from the context). */
export async function contextFiles(dir: string, dockerfile = "Dockerfile"): Promise<string[]> {
  const text = await Bun.file(join(dir, ".dockerignore")).text().catch(() => "");
  const rules = dockerignoreRules(text);
  const canReinclude = rules.some((r) => r.negate);
  const files: string[] = [];
  const walk = async (rel: string): Promise<void> => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true })) {
      const path = rel ? `${rel}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        if (SKIP_DIRS.has(entry.name) || (!rel && SKIP_TOP.has(entry.name))) continue;
        if (!ignored(path, rules) || canReinclude) await walk(path);
      } else if (path === dockerfile || !ignored(path, rules)) {
        files.push(path);
      }
    }
  };
  await walk("");
  return files.sort();
}

/** A tar.gz of the build context, made by the `tar` CLI from the list `contextFiles` gives. */
export async function packContext(dir: string, dockerfile = "Dockerfile"): Promise<Uint8Array> {
  const files = await contextFiles(dir, dockerfile);
  // ACR fails with "failed to download context" on xattr pax headers (macOS adds com.apple.provenance).
  const proc = Bun.spawn(["tar", "-czf", "-", "--no-xattrs", "--null", "-C", dir, "-T", "-"], {
    stdin: new Blob([files.map((f) => `${f}\0`).join("")]),
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, COPYFILE_DISABLE: "1" }, // no macOS `._*` entries
  });
  const [bytes, err, code] = await Promise.all([
    new Response(proc.stdout).arrayBuffer(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  if (code !== 0) throw new Error(`tar failed (${code}): ${err.trim().slice(0, 300)}`);
  return new Uint8Array(bytes);
}

/** Uploads a packed context to the registry's build storage; returns the `relativePath` a run takes. */
export async function uploadSource(bytes: Uint8Array): Promise<string> {
  const slot = await armRequest<{ uploadUrl: string; relativePath: string }>(
    "POST",
    `${registry()}/listBuildSourceUploadUrl?api-version=${API.acrRuns}`,
  );
  const res = await fetch(slot.uploadUrl, { method: "PUT", headers: { "x-ms-blob-type": "BlockBlob" }, body: bytes });
  if (!res.ok) throw new Error(`build source upload: HTTP ${res.status}`); // the URL holds a SAS: never print it
  return slot.relativePath;
}

export interface DockerBuild {
  relativePath: string;
  /** `apps/<app>:d<n>`, without the registry server. */
  image: string;
  dockerfile?: string;
  buildArgs?: Record<string, string>;
}

/** Schedules a linux/amd64 build that pushes `image`; returns the run id. */
export async function scheduleDockerBuild(build: DockerBuild): Promise<string> {
  const run = await armRequest("POST", `${registry()}/scheduleRun?api-version=${API.acrRuns}`, {
    type: "DockerBuildRequest",
    imageNames: [build.image],
    isPushEnabled: true,
    noCache: false,
    dockerFilePath: build.dockerfile ?? "Dockerfile",
    arguments: Object.entries(build.buildArgs ?? {}).map(([name, value]) => ({ name, value, isSecret: false })),
    platform: { os: "linux", architecture: "amd64" },
    sourceLocation: build.relativePath,
    timeout: 3600,
    agentConfiguration: { cpu: 2 },
  });
  const runId = run?.properties?.runId;
  if (!runId) throw new Error("scheduleRun returned no runId");
  return runId;
}

export interface BuildRun {
  runId: string;
  /** Queued, Started, Running, Succeeded, Failed, Canceled, Error or Timeout. */
  status: string;
  done: boolean;
  /** `<server>/<repository>@<digest>`, once pushed. */
  image?: string;
  digest?: string;
  createdAt?: string;
  startedAt?: string;
  finishedAt?: string;
  error?: string;
}

const FINAL = new Set(["Succeeded", "Failed", "Canceled", "Error", "Timeout"]);

export async function getRun(runId: string): Promise<BuildRun> {
  assertName(runId);
  const run = await armRequest("GET", `${registry()}/runs/${runId}?api-version=${API.acrRuns}`);
  const p = run.properties ?? {};
  const out = p.outputImages?.[0];
  return {
    runId,
    status: p.status,
    done: FINAL.has(p.status),
    image: out?.digest ? `${out.registry}/${out.repository}@${out.digest}` : undefined,
    digest: out?.digest,
    createdAt: p.createTime,
    startedAt: p.startTime,
    finishedAt: p.finishTime,
    error: p.runErrorMessage ?? undefined,
  };
}

/** A read-only SAS link to the run's log blob. */
export async function runLogLink(runId: string): Promise<string> {
  assertName(runId);
  const res = await armRequest<{ logLink: string }>(
    "POST",
    `${registry()}/runs/${runId}/listLogSasUrl?api-version=${API.acrRuns}`,
  );
  return res.logLink;
}

/** The log from byte `fromByte` on; poll with the returned `nextByte`. */
export async function readLog(link: string, fromByte = 0): Promise<{ text: string; nextByte: number }> {
  const res = await fetch(link, { headers: { Range: `bytes=${fromByte}-` } });
  if (res.status === 416 || res.status === 404) return { text: "", nextByte: fromByte }; // nothing new yet
  if (!res.ok) throw new Error(`build log: HTTP ${res.status}`);
  const bytes = new Uint8Array(await res.arrayBuffer());
  // A server that ignores Range sends the whole blob (200): skip what was already read.
  const fresh = res.status === 206 ? bytes : bytes.subarray(fromByte);
  return { text: new TextDecoder().decode(fresh), nextByte: fromByte + fresh.length };
}

const pullName = (app: string): string => {
  assertName(app);
  return `${app}-pull`;
};

/** A token that may only pull `apps/<app>`, with a new password; the app's registry secret takes it. */
export async function ensurePullToken(app: string): Promise<{ username: string; password: string }> {
  const name = pullName(app);
  const scopeMap = await armRequest("PUT", `${registry()}/scopeMaps/${name}?api-version=${API.acrTokens}`, {
    properties: { description: `pull apps/${app}`, actions: [`repositories/apps/${app}/content/read`] },
  });
  const token = await armRequest("PUT", `${registry()}/tokens/${name}?api-version=${API.acrTokens}`, {
    properties: { scopeMapId: scopeMap.id, status: "enabled" },
  });
  const expiry = new Date(Date.now() + PULL_PASSWORD_DAYS * 86_400_000).toISOString();
  const creds = await armRequest("POST", `${registry()}/generateCredentials?api-version=${API.acrTokens}`, {
    tokenId: token.id,
    name: "password1",
    expiry,
  });
  const password = creds?.passwords?.find((p: { name: string }) => p.name === "password1")?.value;
  if (!password) throw new Error(`generateCredentials gave no password1 for token ${name}`);
  return { username: creds.username ?? name, password };
}

/** Deletes the app's pull token and its scope map (missing ones are fine). */
export async function deletePullToken(app: string): Promise<void> {
  for (const kind of ["tokens", "scopeMaps"]) {
    await armRequest("DELETE", `${registry()}/${kind}/${pullName(app)}?api-version=${API.acrTokens}`).catch(notFoundOk);
  }
}

/** Deletes the repository `apps/<app>` through the registry's own API (ARM has no call for it). */
export async function deleteRepository(app: string): Promise<void> {
  assertName(app);
  const service = AZURE.acrServer;
  const form = (fields: Record<string, string>) => ({
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams(fields),
  });
  const exchange = await fetch(
    `https://${service}/oauth2/exchange`,
    form({ grant_type: "access_token", service, access_token: await bearer() }),
  );
  if (!exchange.ok) throw new Error(`ACR token exchange: HTTP ${exchange.status}`);
  const { refresh_token } = (await exchange.json()) as { refresh_token: string };
  const scoped = await fetch(
    `https://${service}/oauth2/token`,
    form({ grant_type: "refresh_token", service, scope: `repository:apps/${app}:delete`, refresh_token }),
  );
  if (!scoped.ok) throw new Error(`ACR scoped token: HTTP ${scoped.status}`);
  const { access_token } = (await scoped.json()) as { access_token: string };
  const res = await fetch(`https://${service}/acr/v1/apps/${app}`, {
    method: "DELETE",
    headers: { Authorization: `Bearer ${access_token}` },
  });
  if (!res.ok && res.status !== 404) throw new Error(`delete repository apps/${app}: HTTP ${res.status}`);
}

function notFoundOk(e: unknown): void {
  if ((e as { status?: number }).status !== 404) throw e;
}
